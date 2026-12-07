# Research: Shaman Serving, Peer Routing, TLS Resumption, Relay Address, and Approval Posture Seams

- **Resolves:** [#1054](https://github.com/jake-tucker/shaman/issues/1054) (Part of Map [#1053](https://github.com/jake-tucker/shaman/issues/1053))
- **Baseline commit:** `d0acc7dcff73840b937865813f12318b00f40436` (`d0acc7dc`)
- **Primary sources inspected:** Workspace Rust crates (`src/`, `crates/*`, `tests/`), `.github/workflows/build.yml`, `Cargo.lock`, `CONTEXT.md`, `docs/adr/*`, `docs/relay/*`, and vendored `rustls 0.23.43` crate source.

---

## Executive Summary & Inputs to Blocked Decisions

| Downstream ticket | Key primary-source findings from this research |
| --- | --- |
| **#1056** (Peer-to-remote hop denial, `PROTOCOL_FLOOR`, relay HTTPS) | • `ANY /v1/remotes/{name}/{*path}` is currently classed `PeerRouteClass::Api` in `src/serving.rs:2393-2437` and listed in `crates/shaman-pairing-wire/pairing-wire.json:143`, allowing peer C to hop through B onto B's remote A (#646).<br>• **Zero** Clients (TUI, desktop, thin client), Sidekicks, remote brokered Subagents, or tests legitimately call `/v1/remotes/...` over `/v1/pairing/proxy/...`.<br>• Removing `ANY /v1/remotes/{name}/{*path}` from `peer_route_class` forces removing it from `crates/shaman-pairing-wire/src/pairing.rs:159` (`the_pairing_wire_schema_holds_every_route_a_peer_may_ask_and_no_other`), which `shaman-pairing-wire`'s CI judge marks `ChangeKind::Removed` (breaking) and requires bumping `PROTOCOL_FLOOR` from `136` to the PR's new `PROTOCOL_VERSION` (≥ `140`).<br>• Tightening `shaman_relay_address::canonical_address` automatically guards all entry points (CLI, TUI, desktop, Settings, Invites, `OFFERED_RELAYS_PATH`, `shaman-relay`), **except** already-persisted entries loaded verbatim from `relays.json` (`RelayClient::new`) and `remotes.json` (`Redeemer::new`) and dialed directly by `Dialer::open`. |
| **#1057** (Per-peer access levels, route authorization, remote-agent gating) | • `forward_peer_api` (`src/serving.rs:2265-2277`) **already** attaches `FORWARDED_PEER_HEADER` (`ForwardedPeer { fingerprint, name }`) + constant-time `FORWARDED_AUTHOR_PROOF_HEADER` on **every** proxied Peer request, and `AUTHOR_HEADER` (`Author::PeerSidekick`) only on the 7 routes in `takes_an_author` (`src/serving.rs:2338-2354`).<br>• `peer_route_class` (`src/serving.rs:2393-2437`) is currently a single global denylist returning `Api | Administration | LoopbackOnly` with no per-peer policy parameter; it sits ahead of `forward_to_local_api` and is the natural gate for coarse route classes.<br>• `Peer` (`crates/shaman-protocol/src/lib.rs:3314-3323`) is **loopback administration only** (absent from `pairing-wire.json`), so adding peer access-level/policy fields to `StoredPeer` and `Peer` requires zero Pairing-wire compatibility work unless exposed to the Peer itself. |
| **#1058** (Approval-posture ceilings for peer-initiated work & remote brokered Subagents) | • `PostureLevel` (`src/sessions/posture/table.rs:20-136`, ADR-0036) **already** defines a 4-level total order (`AsksForConsent < RunsRoutineWork < RunsContained < RunsUnrestricted`) across Claude, Codex, Copilot, and ACP with a tested non-escalation invariant (`PostureLevel::of(&equivalent) <= PostureLevel::of(&value)`).<br>• Today, `create_session` (`src/server.rs:4115`) and `update_approval_posture` (`src/server.rs:4135`) do **not** inspect `forwarded_peer`; only 7 handlers (`brokered.rs` × 5, `delete_session`, `move_session`) call `asking_peer`.<br>• Remote brokered Subagents adopt `spawner_posture` verbatim (same provider) or via `PostureLevel::canonical` (cross-provider) at three seams: `POST /v1/brokered-subagents`, `POST /v1/sessions/{id}/delegations`, and `PUT /v1/sessions/{id}/remote-parent-posture` (`src/server/brokered.rs`, `src/sessions/posture.rs`, `src/sessions/peer_owned.rs`).<br>• Provider quirk `#794`: Claude CLI refuses live transitions to `bypassPermissions` unless launched with `--dangerously-skip-permissions` / `--allow-dangerously-skip-permissions`, marking posture `Failed` on retry; Codex defers mid-turn posture changes to `NextTurn`; Copilot and ACP apply immediately client-side. |
| **#1059** (TLS session resumption, peer metadata, CLI/TUI/desktop revocation UX) | • Both `ServerConfig`s in `src/serving.rs:1605-1633` (direct `listener` and Relay-carried `carried`) leave rustls 0.23.43 defaults: `ServerSessionMemoryCache::new(256)` + `send_tls13_tickets = 2`. On resumption, rustls skips `CertificateRequest` and `PinnedPeers::verify_client_cert` (`rustls-0.23.43/src/server/tls13.rs:350-421`).<br>• **Critical `rustls 0.23.43` finding:** `StoresServerSessions::put(key, value)` receives only opaque `pub(crate)` `ServerSessionValue::get_encoding()` bytes with no peer-cert/fingerprint parameter (`server_conn.rs:62-80`, `msgs/persist.rs:320-396`). True per-key ticket eviction is not supported by rustls's public API; practical options are (a) disable resumption (`NoServerSessionStorage` + `send_tls13_tickets = 0`) or (b) wrap a shared cache and `clear_all()` on peer withdrawal/removal.<br>• Pairing clients keep **one multiplexed HTTP/2 connection per way** (`PairingHttpClient`), so full handshakes happen only on initial dial, network drop, or iOS app wake after socket loss; discrete TPM 2.0 servers pay ~70–120 ms serialized on `HardwareSigner`'s dedicated thread per full handshake (ADR-0097).<br>• `StoredPeer` (`src/serving.rs:560-573`) has `#[serde(deny_unknown_fields)]` and records no `paired_at` or `last_seen_at`; `/v1/events` SSE does **not** push peer changes; `ServeCommand` (`src/cli.rs:126-133`) has only `Invite`; `shaman-desktop` has zero peer-management UI (only `serving.*` settings). |

---

## 1. Peer Routing & Pairing Wire (#646, ADR-0078)

### 1.1 End-to-End Peer Proxy & Hop-Forwarding Trace

1. **Serving listener routes (`src/serving.rs:2442-2452`)** — The Serving listener (`listener_routes()`) exposes six routes:
   - `GET /health` (`serving_health`)
   - `POST /v1/pairing/enroll` (`enroll_peer`)
   - `POST /v1/pairing/withdrawal` (`withdraw_peer`)
   - `GET /v1/pairing/offered-relays` (`tell_offered_relays`)
   - `POST /v1/pairing/offer` (`take_offer_word`)
   - `ANY /v1/pairing/proxy/{*path}` (`forward_peer_api`)

2. **Ingress gate in `forward_peer_api` (`src/serving.rs:2172-2307`)**:
   - **Enrollment check (`src/serving.rs:2178-2184`)**: Resolves `connection.peer_key` against `state.controller.enrolled_peer(key)` (constant-time comparison against `PeerRecords` in `src/serving.rs:248-253`); returns `401 Unauthorized` if not enrolled (including revoked tombstones and withdrawn peers).
   - **Protocol compatibility check (`src/serving.rs:2185-2190`, `1683-1691`)**: `peer_speaks(&fingerprint, request.headers())` checks `x-shaman-protocol-version` and optional `x-shaman-protocol-floor` against `PROTOCOL_FLOOR = 136` / `PROTOCOL_VERSION = 139`, marking `Peer.behind` if the peer is below floor.
   - **Prefix stripping & canonicalization (`src/serving.rs:2191-2207`, `2309-2313`)**: Strips `PEER_API_PREFIX` (`"/v1/pairing/proxy"`, `crates/shaman-pairing/src/lib.rs:161`), parses the remainder as a `Uri`, and normalizes via `canonical_forward_path` (`reqwest::Url::parse("http://shaman.invalid{uri}")`).
   - **Route classification (`src/serving.rs:2208-2212`, `2357-2437`)**: Calls `peer_route_class(request.method(), &canonical_path)`. First runs `route_as_meant(path)` (up to `MOST_ROUTE_DECODES = 3` percent-decoding passes; refuses anything still changing after 3 passes as `Administration`, lowercases, splits on `/` and `\`, resolves `.` and `..`). Then classifies:
     - `PeerRouteClass::LoopbackOnly` (`404 Not Found`): `crate::broker::is_broker_path(path)`.
     - `PeerRouteClass::Administration` (`403 Forbidden`):
       - `POST /v1/settings`
       - `POST /v1/server/stop`
       - `/v1/pairing` and `/v1/pairing/*`
       - `/v1/relays` and `/v1/relays/*`
       - `/v1/server/identity` and `/v1/server/identity/*`
       - `/v1/providers` and `/v1/providers/*`
       - `/v1/events`
       - `/v1/onboarded`
       - `/v1/update` and `/v1/update/*`
       - `/v1/workspaces/recent`
     - `PeerRouteClass::Api`: **Everything else** — including `/v1/remotes/{name}/{*path}` (the root cause of #646).
   - **Route-table allowlist (`src/serving.rs:2217-2222`)**: Verifies the canonical path matches an entry in `crate::server::served_api_routes()` (`src/server.rs:3727-3860`), returning `404 Not Found` otherwise. Because `served_routes` registers `.any("/v1/remotes/{name}/{*path}", proxy_remote)` at `src/server.rs:3754`, `/v1/remotes/{name}/{*path}` passes both `peer_route_class` and `served_api_routes()`.
   - **Header sanitization & vouching (`src/serving.rs:2233-2302`)**:
     - Captures peer-supplied `AUTHOR_HEADER` (`claimed`), `ACT_HEADER` (`act`), `PAIRING_PROTOCOL_HEADER` (`stated`), and `Accept-Encoding: gzip`.
     - Strips `AUTHOR_HEADER`, `ACT_HEADER`, `FORWARDED_AUTHOR_PROOF_HEADER` (`x-shaman-forwarded-author-proof`), `FORWARDED_PEER_HEADER` (`x-shaman-forwarded-peer`), and all hop-by-hop headers (`remove_hop_by_hop_headers`).
     - Builds `vouched` headers (`local_forward_headers(&local_api.token)` adding the local Server's own loopback Bearer token) and appends:
       - `PAIRING_PROTOCOL_HEADER` (if stated)
       - `FORWARDED_PEER_HEADER`: base64url(JSON) of `ForwardedPeer { fingerprint, name }` (`crates/shaman-pairing/src/lib.rs:512-532`)
       - `FORWARDED_AUTHOR_PROOF_HEADER`: per-process random base64url secret minted at `ServingController` startup (`src/serving.rs:204, 846`), checked via constant-time `ct_eq` in `ServingController::proven` (`src/serving.rs:1730-1740`)
       - `AUTHOR_HEADER`: **only** if `claimed.is_some()` AND `takes_an_author(method, &canonical_path)` (`src/serving.rs:2338-2354`), rewritten to `Author::PeerSidekick { peer, fingerprint, act }`. If `claimed.is_some()` on a route not in `takes_an_author`, `forward_peer_api` immediately returns `400 Bad Request` (`InvalidCommand`).
   - **Loopback forwarding (`src/serving.rs:2303-2306`, `2457-2493`)**: Forwards to `local_api.base_url` with the Server's own loopback token.

3. **Why #646 succeeds at `proxy_remote` (`src/server.rs:3297-3330`, `src/serving.rs:2555-2580`, `crates/shaman-pairing/src/redeemer.rs:640-738`)**:
   - `proxy_remote` (`src/server.rs:3297-3330`) checks only `is_authenticated` (passes because `forward_peer_api` added B's loopback Bearer token) and `request.headers().contains_key(AUTHOR_HEADER)` (`src/server.rs:3322-3324`). It does **not** check `FORWARDED_PEER_HEADER` (`asking_peer`).
   - Thus a Peer Sidekick carrying `AUTHOR_HEADER` is refused at `forward_peer_api` (`takes_an_author` is false for `/v1/remotes/...`) and would also be refused at `proxy_remote:3322`, **but** a plain Peer request (without `AUTHOR_HEADER`) passes straight into `crate::serving::proxy_remote` -> `Redeemer::ask_remote` (`crates/shaman-pairing/src/redeemer.rs:640-738`), which strips `AUTHOR_HEADER`, `FORWARDED_AUTHOR_PROOF_HEADER`, and `FORWARDED_PEER_HEADER` (`redeemer.rs:665-667`), prepends `/v1/pairing/proxy`, and dials B's Remote A under **B's** mTLS identity key.

### 1.2 Complete Inventory of Pairing Wire API Routes

`crates/shaman-pairing-wire/pairing-wire.json` currently holds **57** API routes (every route in `served_api_routes()` where `peer_route_class == Api`, verified by `the_pairing_wire_schema_holds_every_route_a_peer_may_ask_and_no_other` at `src/serving.rs:4105-4128`):

| Category | Routes (`crates/shaman-pairing-wire/pairing-wire.json`) |
| --- | --- |
| **Hop proxy (#646 defect)** (1) | `ANY /v1/remotes/{name}/{*path}` |
| **Read-only status, catalogs & metrics** (12) | `GET /health`, `GET /v1/session-events`, `GET /v1/models`, `POST /v1/skills`, `GET /v1/workspaces`, `GET /v1/workspaces/directory`, `GET /v1/attachments/{attachment_id}`, `HEAD /v1/attachments/{attachment_id}`, `GET /v1/sessions`, `POST /v1/usage-metrics`, `POST /v1/usage-metrics/insights`, `POST /v1/workspaces/resolve` |
| **Catalog refresh / warm / landing prefs** (4) | `POST /v1/models/refresh`, `POST /v1/models/warm`, `POST /v1/skills/refresh`, `PUT /v1/landing-agent-selection` |
| **Read-only single-Session views** (9) | `GET /v1/sessions/{session_id}`, `GET /v1/sessions/{session_id}/with-summary`, `GET /v1/sessions/{session_id}/outline`, `GET /v1/sessions/{session_id}/reading`, `GET /v1/sessions/{session_id}/events`, `GET /v1/sessions/{session_id}/subagent-tree`, `GET /v1/sessions/{session_id}/title/proposal`, `GET /v1/sessions/{session_id}/context`, `GET /v1/sessions/{session_id}/activities/{activity_id}/diffs` |
| **Workspace & checkout mutations** (7) | `POST /v1/workspaces/icon`, `POST /v1/workspaces/description`†, `POST /v1/workspaces/clone`†, `POST /v1/workspaces/sidekick`, `POST /v1/checkouts/prepare`, `POST /v1/checkouts/removal-preview`, `POST /v1/checkouts/remove` |
| **Attachment upload** (1) | `POST /v1/attachments` |
| **Session lifecycle & steering mutations** (18) | `POST /v1/sessions`, `DELETE /v1/sessions/{session_id}`, `POST /v1/sessions/{session_id}/agent-selection`, `POST /v1/sessions/{session_id}/approval-posture`, `POST /v1/sessions/{session_id}/settlement`†, `POST /v1/sessions/{session_id}/icon`, `POST /v1/sessions/{session_id}/title`, `POST /v1/sessions/{session_id}/move`†, `POST /v1/sessions/{session_id}/title/proposal`, `POST /v1/sessions/{session_id}/viewed`, `POST /v1/sessions/{session_id}/prompts`†, `POST /v1/sessions/{session_id}/prompts/{prompt_id}/promote`, `POST /v1/sessions/{session_id}/prompts/{prompt_id}/cancel`, `POST /v1/sessions/{session_id}/questionnaires/{id}`†, `POST /v1/sessions/{session_id}/approvals/{id}/decision`, `POST /v1/sessions/{session_id}/interrupt`†, `POST /v1/sessions/{session_id}/compact` |
| **Remote brokered Subagent routes (owning Peer, ADR-0095)** (5) | `POST /v1/brokered-subagents`, `GET /v1/sessions/{session_id}/brokered-reading`, `POST /v1/sessions/{session_id}/delegations`, `PUT /v1/sessions/{session_id}/remote-parent-posture`, `GET /v1/sessions/{session_id}/brokered-events` |

_(† = the 7 routes permitted to carry `AUTHOR_HEADER` for a Peer Sidekick in `takes_an_author`, `src/serving.rs:2338-2354`.)_

### 1.3 Verification: Does Anything Legitimately Call `/v1/remotes/...` Over `/v1/pairing/proxy/...`?

**No.** Exhaustive workspace search across `crates/`, `src/`, `tests/`, and `ios/` confirms **zero** legitimate multi-hop callers:

- **TUI & Desktop app (`crates/shaman-managed-client/src/loopback.rs:1-60, 256, 475-480`)**: Reach a paired Remote by sending **loopback** requests to their *own* local Server's `/v1/remotes/{name}/...` (1 hop: local Server's `proxy_remote` forwards to the Remote's `/v1/pairing/proxy/{path}`). They never send `/v1/remotes/...` as `{path}` to a Remote.
- **Thin client / iOS (`crates/shaman-thin-client/`)**: Zero references to `/v1/remotes/`. It pairs directly with each Serving Server and dials each directly over `/v1/pairing/proxy/...` via `Redeemer::ask_remote`.
- **Sidekick & Remote brokered Subagents (`src/server/operations/origins.rs:1-14, 251, 473`, `ADR-0095:16`)**: Reach a Remote via `crate::serving::proxy_remote(&self.redeemer, name, request, author)` directly to `/v1/pairing/proxy/<session-api-path>`. Remote brokered Subagents on Server B have `list_remotes` and `origin` withheld (`ADR-0095:16`), preserving ADR-0044's no-remote-of-remote invariant.
- **Integration tests (`tests/server_integration.rs`, `tests/server_integration/relays/*.rs`, `tests/session_integration/**/*.rs`, `tests/support/paired_servers.rs:283`)**: Every test hitting `/v1/remotes/{name}/...` sends that request to a **local Server's loopback API** (single-hop proxy). No test calls `/v1/pairing/proxy/v1/remotes/...` (and `src/route_table.rs:201-204` only unit-tests route-pattern matching of `ANY /v1/remotes/{name}/{*path}`).

### 1.4 Exact Mechanics & Consequences of Removing `ANY /v1/remotes/{name}/{*path}` Under ADR-0078

Current protocol constants (`crates/shaman-protocol/src/lib.rs:96, 105`):
- `PROTOCOL_VERSION = 139`
- `PROTOCOL_FLOOR = 136` (last raised from `117` in ADR-0094 when Subsessions were removed).

Removing `/v1/remotes/*` from peer reach interacts with four enforced invariants:

1. **`peer_route_class` + `the_pairing_wire_schema_holds_every_route_a_peer_may_ask_and_no_other` (`src/serving.rs:2393-2437, 4105-4128`)**:
   - Classifying `path == "/v1/remotes" || path.starts_with("/v1/remotes/")` as `PeerRouteClass::Administration` (returning `403 Forbidden` regardless of spelling/encoding/case/dot-segments via `route_as_meant`) immediately causes `the_pairing_wire_schema_holds_every_route_a_peer_may_ask_and_no_other` to fail with `"the Pairing wire's schema holds [\"ANY /v1/remotes/{name}/{*path}\"], which this Server does not serve a Peer"` until `wire.api("ANY /v1/remotes/{name}/{*path}");` is deleted from `crates/shaman-pairing-wire/src/pairing.rs:159` and `pairing-wire.json` is regenerated via `cargo run -p shaman-pairing-wire -- write`.
   - Defense-in-depth at `proxy_remote` (`src/server.rs:3297-3330`): `proxy_remote` can also check `brokered::asking_peer(&state, request.headers())` and return `403 Forbidden` if `Ok(Some(_))`, preventing any bypass if `peer_route_class` is ever misconfigured.

2. **`shaman-pairing-wire` schema judge (`crates/shaman-pairing-wire/src/compare.rs:111-154, 668-677, 764-792`) & CI job (`.github/workflows/build.yml:133-164`)**:
   - In PR CI (`pairing-wire` job), `cargo run --locked -p shaman-pairing-wire -- check --base <HEAD^1:pairing-wire.json>` compares the new schema against `HEAD^1`.
   - Removing `ANY /v1/remotes/{name}/{*path}` from `api` emits `Change { kind: ChangeKind::Removed, at: "ANY /v1/remotes/{name}/{*path}", ... }` (`compare.rs:669-677, 785-787`), where `ChangeKind::Removed.breaks() == true` (`compare.rs:56-58`).
   - `Verdict::problems()` (`compare.rs:132-151`) enforces **both**:
     1. `current.version > base.version` (move `PROTOCOL_VERSION` past `139`, e.g. to `140`).
     2. When `breaks > 0`, `current.floor` **must equal `current.version`** (`current.floor > base.floor && current.floor == current.version`). Raising `PROTOCOL_FLOOR` only partially (e.g. to `137` when `PROTOCOL_VERSION = 140`) fails `compare.rs:145-151` (`"raise PROTOCOL_FLOOR to 140"`).

3. **Pinned floor unit test (`crates/shaman-pairing-wire/src/lib.rs:76-87`)**:
   - `the_floor_stands_where_the_removal_of_subsessions_raised_it()` explicitly asserts `assert_eq!(PROTOCOL_FLOOR, 136);` and must be updated alongside the ADR recording the deliberate floor lift.

4. **Cross-version tests & runtime consequences**:
   - Compatibility tests (`tests/server_integration/relays/compatibility.rs`, `tests/session_integration/remote_delegation/compatibility.rs`, `crates/shaman-thin-client/tests/compatibility.rs`) derive `OLDER = PROTOCOL_FLOOR - 1` and `NEWER_SPEAKING = { version: PROTOCOL_VERSION + 1, floor: PROTOCOL_FLOOR }` symbolically from the constants, so they adapt automatically. (Note: there is currently no checked-in floor-release binary runner in `.github/workflows/build.yml`; cross-version tests simulate version/floor pairs in-process via `ServerTimings::pairing_protocol`.)
   - **Operational consequence (ADR-0078:29, ADR-0094:20):** Raising `PROTOCOL_FLOOR` to `140` causes upgraded Servers and thin Clients to refuse Pairings with pre-140 Peers (including iOS thin Clients until rebuilt/updated), displaying the standard update prompt naming the side to update while preserving the Pairing so updating heals it without re-pairing.
   - **Alternative (if deferring a floor bump):** Not possible cleanly without either weakening `the_pairing_wire_schema_holds_every_route_a_peer_may_ask_and_no_other` or special-casing a tombstoned route in `shaman-pairing-wire`. Since Map #1053 permits one deliberate `PROTOCOL_FLOOR` bump, bundling the removal of `ANY /v1/remotes/{name}/{*path}` into that single floor lift keeps the schema check exact and zero-exception.

---

## 2. TLS Session Resumption & Revocation (#661)

### 2.1 Current `ServerConfig` & `ClientConfig` Construction

- **Serving side (`src/serving.rs:1605-1633`, `ServingController::serving_tls`)**:
  - Constructs **two** separate `rustls::ServerConfig` instances per `start_serving`:
    1. `ServingTls::listener` (`src/serving.rs:1627-1630`): direct TCP listener, `SingleCertAndKey`, ALPN `[b"h2", b"http/1.1"]`.
    2. `ServingTls::carried` (`src/serving.rs:1631`): Relay-carried WebSocket streams, `MultiplexedOnly` cert resolver (`src/serving.rs:2932-2941`), ALPN `[b"h2"]`.
  - Both pin TLS 1.3 only (`.with_protocol_versions(&[&rustls::version::TLS13])`) and install `Arc::new(PinnedPeers { peers, invites, revocations })` (`src/serving.rs:1614-1618`).
  - **Neither sets `tls.session_storage` or `tls.send_tls13_tickets`**, so both inherit `rustls 0.23.43` defaults from `rustls-0.23.43/src/server/builder.rs:112-124`:
    - `session_storage`: `handy::ServerSessionMemoryCache::new(256)` (separate 256-entry in-memory cache per `ServerConfig`, so listener tickets cannot resume on carried streams and vice versa; cleared on `stop_serving` / Server restart).
    - `ticketer`: `Arc::new(handy::NeverProducesTickets {})` (stateful server-side session storage only; no stateless encrypted tickets).
    - `send_tls13_tickets`: `2` (two single-use tickets issued after every completed handshake, `tls13.rs:1285-1337`, with a 24-hour stateful lifetime at `tls13.rs:1316`).
    - `max_tls13_tickets`: `0` (RFC 9149 client ticket count requests ignored).
- **Dialing / Client side (`crates/shaman-pairing/src/client.rs:1290-1315`, `pinned_tls_config`)**:
  - Builds `ClientConfig` with TLS 1.3 only, `PinnedServerKey` verifier, `identity.signer.tls_client_identity(certificate)`, `enable_sni = false`, `alpn_protocols = vec![b"h2"]`.
  - Does not override `resumption`, so rustls's default in-memory `ClientSessionMemoryCache` stores received tickets per `PairingHttpClient` instance (and therefore attempts PSK-DHE resumption whenever that `PairingHttpClient` redials a way).

### 2.2 `PinnedPeers`, Revocation Tombstones, and Withdrawal Asymmetry

- **`PinnedPeers::verify_client_cert` (`src/serving.rs:3313-3376`)** admits a client certificate during a **full** TLS handshake if ANY of three conditions hold:
  1. `known`: `peer.public_key` matches in `self.peers` (constant-time `ct_eq`).
  2. `invited`: cert CN carries `shaman-invite-<token>` matching an outstanding invite in `self.invites` whose `admits(&key)` holds.
  3. `revoked`: `self.revocations` contains `fingerprint(&key)` with `revoked == true` — a **deliberate tombstone** persisted in `data_dir/revoked-peers.json` (`REVOKED_PEERS_FILE`, `src/serving.rs:131, 1637-1665`) so a revoked Peer completes TLS and receives HTTP `401` on its next probe, making revocation distinguishable from a network drop (`src/serving.rs:3359-3362`).
- **Active connection cut (`ConnectionRevocation`, `src/serving.rs:2989-3015, 3094-3118, 3195-3265`)**:
  - Every accepted connection registers a `ConnectionRevocation` attached to `revocations[peer_id]` (or `awaiting_revocation` if not yet enrolled).
  - `remove_peer` (`src/serving.rs:1256-1280`) removes the `StoredPeer`, calls `revoked.revoke()` (immediately aborting all live `RevocableTlsStream` I/O), persists `revoked-peers.json`, and broadcasts on `gone_peers` (which stops and deletes all peer-owned remote Subagents via `src/server/brokered/cleanup.rs:22-93`).
  - `withdraw_peer` (`src/serving.rs:1288-1304`) removes the `StoredPeer` and broadcasts on `gone_peers`, but leaves **no** revocation tombstone (so a full handshake is refused with `UnknownIssuer`, while the peer may re-pair with a fresh Invite).
- **Why #661 occurs (`rustls-0.23.43/src/server/tls13.rs:120-135, 350-421`)**:
  - On a TLS 1.3 PSK resumption, `handle_client_hello` calls `session_storage.take(ticket)` (`tls13.rs:130-133`), decodes `ServerSessionValue`, copies `resume.client_cert_chain` directly into `cx.common.peer_certificates` (`tls13.rs:352-354`), sets `full_handshake = false`, and **skips** `emit_certificate_req_tls13`, `emit_certificate_tls13`, and `emit_certificate_verify_tls13` (`tls13.rs:398-421`).
  - Consequently, a **withdrawn** Peer (or a certificate minted for a **since-spent** Invite token) holding a ticket from an earlier handshake completes a resumed handshake without `PinnedPeers::verify_client_cert` ever running.
  - Because `forward_peer_api` (`src/serving.rs:2178-2184`), `serving_health`, `withdraw_peer`, `tell_offered_relays` (`src/serving.rs:2751-2756`), and `take_offer_word` all check `enrolled_peer(key)` per HTTP request, **every route still returns `401 Unauthorized`**, and `PairingAcceptor::accept` (`src/serving.rs:3100-3108`) still extracts `peer_key` from the restored `peer_certificates()` so live revocation continues to work. The gap is strictly that the TLS handshake itself admits a withdrawn key (or spent-invite cert) and issues fresh tickets on resumption if `send_tls13_tickets > 0`.

### 2.3 Exact `rustls 0.23.43` APIs & Per-Key Eviction Feasibility

Inspected directly in `rustls-0.23.43/src/server/{builder.rs,handy.rs,server_conn.rs,tls13.rs}` and `src/msgs/persist.rs`:

1. **Disabling resumption completely (`NoServerSessionStorage` + `send_tls13_tickets = 0`)**:
   - `tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});` (`handy.rs:10-25`: `put` returns `false`, `get`/`take` return `None`, `can_cache` returns `false`).
   - `tls.send_tls13_tickets = 0;` (`server_conn.rs:389-399`: skips `ExpectFinished::emit_ticket` completely, sending zero `NewSessionTicket` messages on the wire).
   - Setting both guarantees zero tickets emitted and zero resumptions accepted on both `listener` and `carried` `ServerConfig`s.

2. **Per-key eviction via custom `StoresServerSessions` — API limitation in `rustls 0.23.43`**:
   - Trait signature (`server_conn.rs:62-80`):
     ```rust
     pub trait StoresServerSessions: Debug + Send + Sync {
         fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool;
         fn get(&self, key: &[u8]) -> Option<Vec<u8>>;
         fn take(&self, key: &[u8]) -> Option<Vec<u8>>;
         fn can_cache(&self) -> bool;
     }
     ```
   - `tls13.rs:1298-1311` calls `config.session_storage.put(random_32_byte_id, ServerSessionValue::get_encoding())`.
   - **`persist::ServerSessionValue` is `pub(crate)`** (`msgs/persist.rs:320-396`) — rustls exposes **no** public parser for `value`, **no** peer-certificate or connection-context argument on `StoresServerSessions::put`, and `ServerConnection::set_resumption_data` (`server_conn.rs:705-708`) only embeds bytes inside the private `ServerSessionValue` blob *and* must be set before `ExpectFinished` emits tickets (before `TlsAcceptor::accept` returns and before `verify_client_cert` exposes the cert to connection code).
   - Therefore, **true per-key eviction** in `rustls 0.23.43` is **not cleanly possible** without fragile reverse-engineering of rustls's private `ServerSessionValue` encoding.
   - **Clean alternative if keeping resumption:** Implement a thin `ClearableSessionCache` (`StoresServerSessions` wrapping a `Mutex<LimitedCache>` or bounded `VecDeque`/`HashMap`) shared across `listener` and `carried` (or one per `ServerConfig` registered on `ServingController`), and call `clear_all()` on `withdraw_peer`, `remove_peer`, and `enroll` (for spent invites). Because withdrawals/revocations are rare user actions, flushing all peers' in-memory tickets (forcing at most one full handshake on each remaining peer's next reconnect) closes #661 completely without touching private rustls internals.
   - **Important interaction with `revoked` tombstones:** Note that even with `ClearableSessionCache` or disabled resumption, a **revoked** Peer (as opposed to a **withdrawn** Peer) is intentionally admitted past `PinnedPeers::verify_client_cert` via the tombstone in `revoked-peers.json` (`src/serving.rs:3359-3369`) so it gets HTTP `401` instead of `UnknownIssuer`. Disabling resumption (or clearing the cache) specifically stops **withdrawn** Peers and **spent-invite** certs from bypassing `PinnedPeers`, and guarantees `verify_client_cert` runs on every new TLS connection.

### 2.4 Reconnect Frequency & Hardware-Backed Key Signing Cost Analysis

- **How often handshakes happen (`crates/shaman-pairing/src/client.rs:345-420, 825-884`, `crates/shaman-thin-client/src/lib.rs:329-347`)**:
  - `PairingHttpClient` maintains **one long-lived HTTP/2 connection per `Way`** (`over_ways: HashMap<Way, Arc<SharedConnection>>`), multiplexing all requests and SSE streams (`GET /v1/session-events`, `/v1/sessions/{id}/events`, `/v1/pairing/offered-relays`, `brokered-events`) over that single TLS stream.
  - Connections stay warm via TCP keepalive (`SOCKET_KEEPALIVE = 15s`, `SOCKET_KEEPALIVE_PROBES = 3`, `client.rs:74-77`) and HTTP/2 `PING` keepalive (`keep_alive_while_idle(true)`, `client.rs:957-959`; server-side `src/serving.rs:2160-2161`).
  - A new TLS handshake occurs **only** on:
    1. Initial dial to a Remote (or fallback from direct way to Relay way, plus periodic background direct-way retry while riding a Relay).
    2. Network interface change / sleep-wake / dead connection replacement.
    3. iOS thin Client `came_to_front()` (`crates/shaman-thin-client/src/lib.rs:334-347`): `left_front()` does **not** close connections; short app switches reuse live HTTP/2 streams with zero handshakes. Only when iOS suspends the process long enough for TCP sockets to die does `came_to_front()` redial (1 handshake per paired Remote).
- **Signing cost of a full TLS 1.3 mutual-auth handshake (2 ECDSA P-256 signatures total: 1 server `CertificateVerify` + 1 client `CertificateVerify`)**:
  - **iOS Secure Enclave (ADR-0081:11, 36)**: Synchronous CryptoKit `SecureEnclave.P256.Signing.PrivateKey`, no biometric/passcode gate (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`). Hardware P-256 signing is a few milliseconds (single-digit ms) and happens at most once per Remote after an OS-killed suspension.
  - **macOS Secure Enclave (`crates/shaman-macos-enclave`, ADR-0097:9)**: Fast (a few ms), serialized through `HardwareSigner`'s dedicated OS thread (`sync_channel(16)`, 5 s `sign_timeout`).
  - **Windows CNG TPM 2.0 & Linux `/dev/tpmrm0` discrete TPM (ADR-0097:5, 10-12)**: **~70–120 ms per signature**, strictly serialized on one dedicated OS thread (`HardwareSigner`, bounded `sync_channel(16)`, 5 s `sign_timeout`, 10 s TLS handshake timeout).
  - **Impact comparison:**
    - Under normal steady state (1 HTTP/2 connection per peer), disabling TLS 1.3 resumption adds **zero** runtime overhead after connect and only ~70–120 ms on a Linux/Windows discrete-TPM Server when a Peer actually reconnects.
    - Under a reconnect burst (e.g., 10 peers reconnecting simultaneously after a Relay restart against a discrete-TPM Server), full handshakes queue 10 signatures ≈ 0.7–1.2 s on the `HardwareSigner` thread — well under the 5 s `sign_timeout` and 10 s handshake timeout, though a larger burst (>16 concurrent reconnects) would hit `sync_channel(16)` backpressure if resumption is off (whereas `ClearableSessionCache` lets unaffected peers resume with 0 TPM signatures during a Relay blip, while still evicting all tickets on any peer withdrawal/revocation).

---

## 3. Relay Address Parsing & Validation

### 3.1 Complete Map of `canonical_address` and Its Wrappers

`crates/shaman-relay-address/src/lib.rs:12-30` is the single canonicalizer (`url` crate only, re-exported by `crates/shaman-relay-protocol/src/lib.rs:49`). Currently it accepts any `http` or `https` URL with a non-empty host, no credentials, no query, no fragment, defaulting schemeless input to `https://`, lowercasing host, stripping default port and trailing `/`.

| Layer / Helper | File & Lines | Calls | Purpose |
| --- | --- | --- | --- |
| `canonical_address` | `crates/shaman-relay-address/src/lib.rs:12-30` | `url::Url::parse` | Core parser (allows `http` and `https` for any host) |
| Re-export | `crates/shaman-relay-protocol/src/lib.rs:49` | `shaman_relay_address::canonical_address` | Shared with `shaman-relay` & `shaman-pairing` |
| `holdable_relay_address` | `crates/shaman-protocol/src/relay.rs:31-34` | `canonical_address` + `len <= 512` (`MAX_TOLD_RELAY_LEN`) | Enforces protocol length bound for Settings & thin client |
| `holdable_relay_addresses` | `crates/shaman-protocol/src/relay.rs:39-51` | `holdable_relay_address` + order-preserving dedupe | Normalizes `serving.relays` list |
| `SERVING_RELAYS_LIST` | `crates/shaman-protocol/src/settings.rs:500-510` | `holdable_relay_address` / `holdable_relay_addresses` | Validates Settings UI (TUI + desktop) and `SettingMutation::ServingRelays` |
| Config Document loading | `src/settings.rs:476-485` | `apply_list(SERVING_RELAYS_LIST, ...)` -> `holdable_relay_addresses` | Parses `serving.relays` from `shaman.jsonc` (refuses invalid items with Config Document diagnostic) |
| `relay_address` | `crates/shaman-pairing/src/relay.rs:1325-1337` | `holdable_relay_address` -> `SessionErrorCode::InvalidRelayAddress` | Validates `RelayClient::{add, log_in, ...}` (`relay.rs:658, 695, 808, 833, 1038`), `src/relays.rs:278, 358, 422`, and `src/server/serve.rs:195` (`--relay` on invite) |
| `canonical_relay` | `crates/shaman-pairing/src/lib.rs:1101-1103` | `canonical_address(r).as_deref() == Some(r)` | Validates `Way::Relay` in `parse_invite` (`lib.rs:1095`) and `Telling` (`OFFERED_RELAYS_PATH` lines in `redeemer.rs:2101`) |
| Challenge identity check | `crates/shaman-pairing/src/relay/dial.rs:170` | `canonical_address(&relay) != Some(address)` | Refuses signing proof if Relay claims a different address |
| `Joining::served_through` | `src/relays.rs:894` | `canonical_address(relay)` | Matches offered relay address against held entries |
| Thin client relay login/lookup | `crates/shaman-thin-client/src/lib.rs:360`, `relays.rs:450, 651` | `holdable_relay_address` | Guards `log_in_at_relay` and relay record lookups |
| `shaman-relay` CLI/config | `crates/shaman-relay/src/config.rs:491`, `lib.rs:706-722` | `canonical_address(&public_address)` | Validates Relay's own `public_address` at startup |

### 3.2 Every Entry Point Where a Relay URL Enters or Is Loaded

| Entry point | Path through codebase | Currently calls `canonical_address`? | Gap / Behavior on tightening |
| --- | --- | --- | --- |
| **CLI `shaman relay add`** | `src/cli.rs:500` -> `POST /v1/relays` (`src/server/relays.rs:59`) -> `RelayClient::add` (`relay.rs:658`) | **Yes** (`relay_address`) | Rejected cleanly with `InvalidRelayAddress` |
| **CLI `shaman serve invite --relay`** | `src/cli.rs:147` -> `src/server/serve.rs:195` | **Yes** (`relay_address`) | Rejected cleanly |
| **TUI `/relay` add & `/settings`** | `src/tui/event_loop/own.rs:1027` -> `POST /v1/relays`; Settings via `SERVING_RELAYS_LIST` | **Yes** | Rejected cleanly in UI / API |
| **Desktop Settings (`serving.relays`)** | `crates/shaman-desktop/src/settings` -> `SERVING_RELAYS_LIST` (`settings.rs:500-510`) | **Yes** | Rejected cleanly with inline validation message |
| **Config Document (`shaman.jsonc`)** | `src/settings.rs:480-484` (`apply_list(SERVING_RELAYS_LIST, ...)`) | **Yes** | Invalid non-loopback `http://` entry refused with Config Document diagnostic (other valid entries kept) |
| **Invite payload (`Way::Relay`)** | `crates/shaman-pairing/src/lib.rs:1014-1103` (`parse_invite` -> `well_formed` -> `canonical_relay`) | **Yes** | Invite containing non-loopback `http://` Relay way rejected as `InvalidInvite` |
| **`OFFERED_RELAYS_PATH` stream** | `src/serving.rs:2746` -> `crates/shaman-pairing/src/redeemer.rs:1276, 2101` (`Telling`) | **Yes** (`canonical_relay`) | Offered non-loopback `http://` relay line rejected/ignored by receiver |
| **Relay server `public_address`** | `crates/shaman-relay/src/config.rs:491` & `lib.rs:706-722` | **Yes** | **Note:** `shaman-relay` will also reject non-loopback `http://` `public_address` (currently `lib.rs:716-722` only warns when `certificate.is_some() && public_address.starts_with("http://")`, and `docs/relay/configuration.md:70,106,242` documents `http://` as accepted). |
| **Persisted `data_dir/relays.json`** | `RelayClient::new` (`crates/shaman-pairing/src/relay.rs:585`) -> `Dialer::open` (`dial.rs:118-245`) | **NO (BYPASS GAP)** | Loaded directly from JSON and dialed verbatim! Must be guarded at load time and/or inside `Dialer::open` / `Dialer::websocket` so pre-existing non-loopback `http://` entries cannot be dialed after upgrade. |
| **Persisted `data_dir/remotes.json`** | `Redeemer::new` (`crates/shaman-pairing/src/redeemer.rs`) -> `StoredRemote.ways` (`Way::Relay`) -> `RelayJoiner::join` -> `Dialer::open` | **NO (BYPASS GAP)** | Pre-existing `Way::Relay("http://...")` stored in `remotes.json` bypasses `parse_invite` and reaches `Dialer::open` unless filtered at load/dial time. |

### 3.3 Loopback Detection Edge Cases & Existing Helpers

The codebase already contains two local `on_loopback` helpers — `crates/shaman-pairing/src/relay/dial.rs:279-291` and `crates/shaman-relay/src/github.rs:1361-1370` — both using:
```rust
let host = host.trim_start_matches('[').trim_end_matches(']');
host.eq_ignore_ascii_case("localhost")
    || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
```
Meanwhile, `crates/shaman-pairing/src/client.rs:119` and `crates/shaman-protocol/src/lib.rs:2725` use `ip.to_canonical().is_loopback()`.

Key edge cases for `url::Url` + loopback detection in `shaman-relay-address`:

| Input URL | `url::Url::host()` | `IpAddr::is_loopback()` | `IpAddr::to_canonical().is_loopback()` | Recommendation / Note |
| --- | --- | --- | --- | --- |
| `http://127.0.0.1:8080` | `Host::Ipv4(127.0.0.1)` | `true` | `true` | Allow (standard IPv4 loopback) |
| `http://127.4.5.6:8080` (`127.0.0.0/8`) | `Host::Ipv4(127.4.5.6)` | `true` | `true` | Allow (RFC 1122 loopback block; tested in `dial.rs:516`) |
| `http://[::1]:8080` | `Host::Ipv6(::1)` | `true` | `true` | Allow (IPv6 loopback; tested in `shaman-relay-address/src/lib.rs:48`) |
| `http://localhost:8080` / `http://LocalHost` | `Host::Domain("localhost")` | N/A | N/A | Allow (case-insensitive; `url` lowercases ASCII domain) |
| `http://localhost.:8080` (trailing FQDN dot) | `Host::Domain("localhost.")` | N/A | N/A | Decide explicitly: `eq_ignore_ascii_case("localhost")` rejects it; `trim_end_matches('.')` would accept it. Rejecting trailing dot matches `dial.rs:287`. |
| `http://foo.localhost:8080` (RFC 6761) | `Host::Domain("foo.localhost")` | N/A | N/A | Decide explicitly: OS DNS resolvers vary on `*.localhost`; rejecting `*.localhost` avoids DNS-dependent surprises and matches Map #1053 ("`127.0.0.1`, `::1`, `localhost`"). |
| `http://[::ffff:127.0.0.1]:8080` (IPv6-mapped IPv4) | `Host::Ipv6(::ffff:7f00:1)` | **`false`** | **`true`** | **Subtle mismatch!** `Ipv6Addr::is_loopback()` only matches `::1`. Using `Host::Ipv6(v6)` with `v6.is_loopback()` rejects `[::ffff:127.0.0.1]`; using `IpAddr::V6(v6).to_canonical().is_loopback()` accepts it (and note `url` normalizes `[::ffff:127.0.0.1]` to `[::ffff:7f00:1]`). Also ensure `dial.rs::on_loopback` shares the exact same predicate from `shaman-relay-address` so proxy bypass and `http://` allowance never disagree! |
| `http://0.0.0.0:8080` / `http://[::]:8080` | `Host::Ipv4(0.0.0.0)` / `Host::Ipv6(::)` | `false` | `false` | Reject (unspecified, not loopback) |
| `http://10.0.0.8:8080`, `http://relay.invalid` | Non-loopback | `false` | `false` | Reject (note existing tests to update: `crates/shaman-pairing/src/client.rs:1401, 1508, 1696, 1784` use `"http://relay.invalid"`, and `crates/shaman-pairing/src/relay/dial.rs:524` tests `on_loopback("http://10.0.0.8:8080")`). |

**Error-wording & docs touchpoints when tightening `canonical_address`:**
- `crates/shaman-pairing/src/relay.rs:1332` (`"a Relay's address is an https:// or http:// address..."`)
- `crates/shaman-protocol/src/settings.rs:503, 2277` (`SERVING_RELAYS_LIST` help/validation strings)
- `crates/shaman-relay/src/lib.rs:708, 716-722` and `crates/shaman-relay/src/config.rs:493`
- `docs/relay/configuration.md:70, 106, 242`

---

## 4. Approval Posture & Remote-Agent Enforcement Seams

### 4.1 Posture Model & Cross-Provider Mapping (`CONTEXT.md:310-312`, ADR-0026, ADR-0036, ADR-0093)

- **Consent requests vs. Posture types:**
  - `crates/shaman-protocol/src/approval.rs:1-299` defines runtime consent requests (`Approval`, `ApprovalSubject`, `CommandAction`, `Decision`, `ApprovalOutcome`).
  - `crates/shaman-protocol/src/lib.rs:2501-2652, 3549-3762` defines the native posture enums (`CodexApprovalPolicy` × `CodexSandboxMode`, `ClaudePermissionMode`, `CopilotPermissions`, `AcpPermissions`), the tagged union `ApprovalPosture`, and `SessionApprovalPosture { value, pinned, application }`.
  - Default settings: Claude = `auto`, Codex = `on-request` + `workspace-write`, Copilot = `auto`, ACP = `ask`.

- **Existing 4-level total order (`PostureLevel`, `src/sessions/posture/table.rs:20-136`, ADR-0036)**:

| `PostureLevel` (`Ord`) | Claude (`ClaudePermissionMode`) | Codex (`Policy` · `Sandbox`) | Copilot (`CopilotPermissions`) | ACP (`AcpPermissions`) |
| --- | --- | --- | --- | --- |
| 1. `AsksForConsent` | **`Default`** | **`Untrusted` · `WorkspaceWrite`** (also `Untrusted` · any, `OnRequest` · `ReadOnly`) | **`Ask`** | **`Ask`** |
| 2. `RunsRoutineWork` | **`AcceptEdits`**, `Auto` | **`OnRequest` · `WorkspaceWrite`** (also `OnRequest` · `DangerFullAccess`) | **`Auto`** | _(maps down to **`Ask`**)_ |
| 3. `RunsContained` | **`DontAsk`** | **`Never` · `WorkspaceWrite`** (also `Never` · `ReadOnly`) | _(maps down to **`Auto`**)_ | **`DontAsk`** |
| 4. `RunsUnrestricted` | **`BypassPermissions`** | **`Never` · `DangerFullAccess`** | **`AllowAll`** | **`AllowAll`** |

_(Bold = canonical value returned by `PostureLevel::canonical(column)`. Unknown variants always classify as `AsksForConsent`. Tested invariant at `table.rs:442-452`: `PostureLevel::of(&equivalent) <= PostureLevel::of(&value)`.)_

This existing `PostureLevel` scale is directly reusable as a provider-neutral ceiling comparison (or clamping) primitive for #1058, with one subtle nuance to weigh in #1058:
- Under `PostureLevel`, Codex `(OnRequest, DangerFullAccess)` sits at `RunsRoutineWork` (level 2) while `(Never, ReadOnly)` sits at `RunsContained` (level 3), and Claude `Auto` sits at `RunsRoutineWork` alongside `AcceptEdits`. If a ceiling checks `PostureLevel` alone, `(OnRequest, DangerFullAccess)` passes a `RunsRoutineWork` ceiling; if a ceiling must also bound filesystem sandbox mode or `Auto` classifiers, #1058 should decide explicitly.

### 4.2 How Posture Is Set, Overridden, and Delivered Per Provider

1. **Session creation (`POST /v1/sessions` -> `create_session`, `src/server.rs:4115-4133` -> `SessionOperations::begin_session`, `src/server/operations.rs:559-644`)**:
   - `CreateSessionRequest` (`crates/shaman-protocol/src/lib.rs:8510`) carries optional `approval_posture: Option<ApprovalPosture>`.
   - `decode_posture_command` (`src/server.rs:4885-4901`) rejects unread unknown postures echoed back by an older client (`ClientTooOld`).
   - `begin_session` checks `posture.is_known()` and `posture.governs(&provider)`, pinning `approval_posture` if supplied or otherwise taking `EffectiveSettings` for the Provider.
2. **Live posture override (`POST /v1/sessions/{id}/approval-posture` -> `update_approval_posture`, `src/server.rs:4135-4217` -> `SessionStore::apply_approval_posture_command`, `src/sessions/posture.rs:42-131`)**:
   - `UpdateApprovalPostureRequest` (`crates/shaman-protocol/src/lib.rs:8814`) takes `posture: Option<ApprovalPosture>` (`Some` pins an override; `None` resets to follow Server Settings).
   - Refuses Subagents (`InheritedByParent`, `posture.rs:58-60`).
   - Re-derives all local brokered Subagents beneath the Session (`inherit_tree_postures`, `posture.rs:103-110`) and pushes live updates to both the Session's Provider actor and its derived brokered Subagents (`server.rs:4167-4176`).
   - Also triggers remote parent posture push for any remote brokered Subagents owned by this Server (`src/server/operations/remote_subagents.rs:1092`).
3. **Provider delivery semantics & quirks**:
   - **Claude (`src/provider/claude/session.rs:586-604, 880-902`)**: Launched with `--permission-mode <value>` (never passes `--allow-dangerously-skip-permissions`). Live updates send a control request via `apply_permission_mode`. **Quirk `#794`:** Claude CLI refuses switching to `bypassPermissions` mid-session if not launched with `--dangerously-skip-permissions`; Shaman records `ApprovalPostureApplication::Failed`, retains the requested value, and retries on the next Turn. Also refuses `bypassPermissions` when launched as root/`sudo`.
   - **Codex (`src/provider/codex/session.rs:706-733`)**: Stores `CodexPosture` in `self.context.posture`; returns `ProviderPostureApplication::NextTurn` if `has_active_work` is true (takes effect on next Turn), or `Applied` if idle.
   - **Copilot (`src/provider/copilot/session.rs:1239-1255`)**: Calls `self.approvals.adopt_posture(&self.native, permissions)` immediately, returning `Applied` even mid-Turn.
   - **ACP (`src/provider/acp/session.rs:1003-1012`, ADR-0093)**: Client-side enforcement via `self.core.permissions.adopt(&posture)`, returning `Applied` immediately even mid-Turn.

### 4.3 Remote Brokered Subagent Posture Inheritance & Push (ADR-0095)

Remote brokered Subagents run as peer-owned Sessions on Serving Server B (`remote_parent: Some(RemoteParent)`). Their posture ignores Server B's own Provider Settings (`CONTEXT.md:311`) unless the spawner supplies `None`:

1. **Spawn (`POST /v1/brokered-subagents` -> `src/server/brokered.rs:140-287` -> `src/sessions/peer_owned.rs:338-342`)**:
   - Owning Peer A sends `SpawnBrokeredSubagentRequest.spawner_posture: Option<InheritedApprovalPosture>` (`crates/shaman-protocol/src/brokered.rs:57, 91`).
   - Server B validates `posture_known` (`brokered.rs:159`), converts via `peer_spawners_posture` (`src/sessions/posture.rs:355-363`), and calls `brokered_subagent_posture` -> `derived_posture` (`posture.rs:378-425`): same Provider inherits verbatim; different Provider maps via `PostureLevel::of(&spawner.value).canonical(column)`.
2. **Delegation / Resume (`POST /v1/sessions/{id}/delegations` -> `src/server/brokered.rs:387-493`)**:
   - Owning Peer A sends `SendBrokeredDelegationRequest.spawner_posture` (`brokered.rs:241, 259`).
   - Server B calls `state.sessions.adopt_remote_parent_posture(session_id, sent.spawner_posture)` (`src/sessions/posture.rs:310-349`) and `apply_live_posture_updates` **before** delivering the steer/resume/queued delegation (`brokered.rs:455-460`).
3. **Live Push (`PUT /v1/sessions/{id}/remote-parent-posture` -> `src/server/brokered.rs:521-559`)**:
   - Owning Peer A pushes `UpdateRemoteParentPostureRequest.spawner_posture` (`brokered.rs:296-298`).
   - Server B runs `adopt_remote_parent_posture` + `apply_live_posture_updates`, cascading down all B-local descendants (`inherit_tree_postures`, `posture.rs:335-347`).

**Enforcement seam note for #1058:** If Serving Server B enforces a per-peer (or global remote) posture ceiling, clamping or refusing in **four** seams covers 100% of peer-initiated work:
1. `create_session` (`src/server.rs:4115`) — both explicit `request.approval_posture` and the fallback to Server Settings (if the Server's own default exceeds the peer's ceiling!).
2. `update_approval_posture` (`src/server.rs:4135`) — both explicit override (`Some`) and reset-to-settings (`None`).
3. `spawn_brokered_subagent` (`src/server/brokered.rs:140` / `peer_owned.rs:338`) — `spawn.spawner_posture` (and its derived value on the target provider).
4. `adopt_remote_parent_posture` (`src/sessions/posture.rs:310`, shared by `send_brokered_delegation` and `update_remote_parent_posture`).

### 4.4 Trace of `Author` and `ForwardedPeer` Into Session API Handlers

`forward_peer_api` (`src/serving.rs:2265-2302`) vouches **both** headers on loopback requests using `FORWARDED_AUTHOR_PROOF_HEADER`:

| Header / Helper | Set when? | Verified by | Handlers currently calling it |
| --- | --- | --- | --- |
| `FORWARDED_PEER_HEADER` (`ForwardedPeer { fingerprint, name }`) via `brokered::asking_peer` (`src/server/brokered.rs:56-74`) | **Always** on every Peer request proxied by `forward_peer_api` | `ServingController::forwarded_peer` (`src/serving.rs:1716-1727`) | **Only 7 handlers:** `spawn_brokered_subagent` (`brokered.rs:144`), `read_brokered_subagent` / `send_brokered_delegation` / `update_remote_parent_posture` / `brokered_events` (`brokered.rs:353`), `delete_session` (`src/server.rs:5461`), `move_session` (`src/server.rs:5670`). |
| `AUTHOR_HEADER` (`Author::PeerSidekick { peer, fingerprint, act }`) via `act_author` (`src/server.rs:4960-4971`) | Only when Peer sends `AUTHOR_HEADER` on one of the 7 `takes_an_author` routes (`src/serving.rs:2338-2354`) | `ServingController::forwarded_author` (`src/serving.rs:1698-1709`) | **7 Sidekick-capable handlers:** `admit_prompt` (`4351`), `submit_questionnaire` (`4536`), `interrupt_session` (`4617`), `settle_session` (`5544`), `move_session` (`5663`), `set_workspace_description` (`5831`), `clone_workspace` (`5889` — requires `Some(author)`). |
| `users_act_refused` (`src/server.rs:4977-4983`) | Refuses `Some(Author)` | `act_author` | `prepare_checkout` (`3949`), `create_session` (`4116`). _(Note: `update_approval_posture` at `4135` and `submit_decision` do not call `users_act_refused` directly because `forward_peer_api` already refuses `AUTHOR_HEADER` on any route outside `takes_an_author`.)_ |

**Key takeaway for #1057 & #1058:** Every Session API handler on the Server **already receives** a cryptographically-vouched `FORWARDED_PEER_HEADER` whenever a request came from a Peer (and receives no header when it came from a local Client). Any route-level peer policy can either be enforced centrally in `forward_peer_api` (`src/serving.rs`) using `StoredPeer`'s policy looked up alongside `enrolled_peer(key)` (zero extra hop to local API for denied routes!), or inside specific handlers via `brokered::asking_peer` (needed for payload-dependent checks like approval-posture ceilings and session-ownership checks).

---

## 5. Peer Persistence & Management Surfaces (#654)

### 5.1 Storage Schema (`StoredPeer` / `peers.json`) & Protocol Type (`Peer`)

- **On-disk record (`src/serving.rs:130, 560-573`)** in `data_dir/peers.json` (written atomically via `write_private_json` in `PeerRecords::change`, `src/serving.rs:230-325`):
  ```rust
  #[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
  #[serde(deny_unknown_fields)]
  struct StoredPeer {
      id: String,                    // SHA-256 fingerprint of public_key
      public_key: Vec<u8>,           // DER SPKI bytes
      #[serde(default)]
      name: String,                  // Peer-claimed hostname / device name, disambiguated via peer_name()
      #[serde(skip_serializing_if = "Option::is_none")]
      offer: Option<StoredHeldOffer>,
  }
  ```
  - **Missing metadata (#654):** Neither `paired_at` nor `last_seen_at` (nor access level / posture ceiling) is stored today. Note also that `last_seen_at` should be debounced/throttled (or kept in memory + periodic flush, similar to `Redeemer::store_told_soon` at `crates/shaman-pairing/src/redeemer.rs:1385`) rather than rewriting `peers.json` synchronously on every HTTP request!
  - **Serialization note:** `#[serde(deny_unknown_fields)]` is set on `StoredPeer`. New fields must have `#[serde(default)]` to load existing `peers.json` cleanly (and dropping `deny_unknown_fields` or keeping it is a downgrade consideration for `data_dir`).
  - **Re-enrollment (`src/serving.rs:1828-1839`):** Re-enrolling an existing `id` updates `public_key`, `name`, and `offer` in place; new policy/timestamp fields must define explicit overwrite vs. preserve behavior on re-enrollment.

- **Wire type (`crates/shaman-protocol/src/lib.rs:3314-3323`)**:
  ```rust
  pub struct Peer {
      pub id: String,
      pub fingerprint: String,
      pub name: String,
      #[serde(default)]
      pub behind: bool,
  }
  ```
  - **`Peer` is loopback administration only** — verified absent from `crates/shaman-pairing-wire/pairing-wire.json` (`GET /v1/pairing/peers` and `DELETE /v1/pairing/peers/{peer_id}` are blocked by `peer_route_class` under `pairing_management`). Local Clients and Server match `PROTOCOL_VERSION` exactly (`ADR-0078:18`), so extending `Peer` and adding peer-management administration routes does **not** touch the Pairing wire.

### 5.2 Server Routes, Event Stream, and Cleanup Hooks

- **Routes (`src/server.rs:3759-3760, 3269-3274, 3413-3425`)**:
  - `GET /v1/pairing/peers` -> `Vec<Peer>` (`state.serving.list_peers()`).
  - `DELETE /v1/pairing/peers/{peer_id}` -> `204 No Content` (`state.serving.remove_peer(&peer_id)`).
  - There is currently **no** `PATCH /v1/pairing/peers/{peer_id}` (or equivalent) route to update peer policy/metadata after pairing.
- **SSE Event Stream gap (`src/server.rs:2960-3120`)**:
  - `ServingController::peer_changes(&self) -> watch::Receiver<u64>` (`src/serving.rs:1326-1328`) already exists, but is currently subscribed **only** by `src/identity_admin.rs:264`.
  - `GET /v1/events` (`src/server.rs:2960-3120`) streams `settings`, `model_catalog`, `relays`, `offers`, `short_code`, `invite`, `listener`, `onboarded`, `remotes`, `identity`, and `updates`, but **does NOT stream `peers`**.
  - Consequently, clients do not receive live peer-list updates (withdrawals, CLI removals, or policy edits from another client) unless they explicitly poll `GET /v1/pairing/peers`.
- **Cleanup on removal/withdrawal (`src/server/brokered/cleanup.rs:22-93`)**:
  - `remove_peer` and `withdraw_peer` both broadcast the peer's fingerprint on `gone_peers` (`src/serving.rs:1278, 1302`), triggering `forget_gone_peers` to stop and cascade-delete all peer-owned remote brokered Subagents on disk (with startup sweep and retry).

### 5.3 Client, CLI, and Desktop Surfaces

| Surface | Primary source | Current peer-management capability | Gap for #654 / #1059 |
| --- | --- | --- | --- |
| **Managed Client SDK** | `crates/shaman-managed-client/src/administration.rs:140-165`, `lib.rs:734-748` | `list_peers() -> Result<Vec<Peer>>`, `remove_peer(peer_id) -> Result<()>` | Ready to reuse from CLI, TUI, and desktop; needs new methods if peer update/policy routes are added. |
| **CLI (`shaman serve ...`)** | `src/cli.rs:125-134, 201-229` | `ServeCommand` has **only** `Invite(InviteArguments)`. | Missing peer list & remove commands (#654), name/fingerprint-prefix resolution (with ambiguity and not-found errors), and policy flags on `serve invite` / peer update. |
| **TUI `/serve` overlay** | `src/tui/serve_overlay.rs:172-184, 1260-1378`, `src/tui/render.rs:2607-2649`, `src/tui/keymap.rs:713`, `src/tui/event_loop/own.rs:418, 490, 961, 993` | Lists `Peer` (`name`, wrapped `fingerprint`, `"Too old · update Shaman there"` when `behind`), arms/confirms removal with double-press `x` (`ServeRemovePeer`). Polls `list_peers` on open, on invite redemption, and after removal. | Does not receive live updates on withdrawal/CLI removal (no `/v1/events` peer stream); has no display/editing for `paired_at`, `last_seen_at`, access level, or posture ceiling. |
| **Shared Client Model** | `crates/shaman-client-model/src/commands.rs:394`, `events.rs:130, 141` | Defines `SemanticCommandId::ServeRemovePeer` (`"serve.peer.remove"`) and receives `ServingListener` / `InviteStanding` events, plus renders `"from <peer>"` on peer-owned Subagents (`client/subagents.rs:137`). | Holds **no** `peers: Vec<Peer>` state, no `Peers` event variant, and no shared serving/peer overlay model. |
| **Desktop App (`shaman-desktop`)** | `crates/shaman-desktop/src/settings/tests.rs:461-465`, `src/served.rs:2781-2884` (tests only) | Exposes `serving.enabled`, `serving.listener`, `serving.port`, `serving.bindAddress`, `serving.relays` in the Settings view (`Orchestration` group). Calls `list_peers`/`remove_peer` only in integration tests (`served.rs`). | **Zero** production UI for viewing enrolled peers, issuing invites, editing peer policy, or revoking a peer — desktop users must currently use TUI `/serve` (or the future CLI). |
