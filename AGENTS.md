You have access to the following codebases under ./references/ you should use for inspiration
- t3code - The main inspiration for the core provider setup & server architecture
- opencode - Use as a reference for how the TUI should look and function
- codex - OpenAI's CLI application for using thier models, use when building our Codex integration
- copilot-sdk - GitHub Copilot SDK. Use for building the Copilot integrations

## Development Notes
- Shaman supports the Native Providers Codex, Copilot, and Claude, and ACP Providers hosted through the Agent Client
  Protocol; additional Providers may be added later.
- Build Provider functionality across all of them through generic interfaces that can support future Providers.
- This application is very early in development. Freely make breaking changes if they result in better code.
- Do not account for backwards compatibility with previous versions, but for the two wires below.
- The Relay is one exception: once it is released, what a Server and a Relay say to each other, what a Relay stores, and a Server's identity key and Logins stay backward compatible (ADR-0047). Until that first release it changes as freely as everything else.
- The Pairing is the other (ADR-0078): everything a Peer may ask of a Serving Server, the pairing ceremony included, stays backward compatible in both directions down to `PROTOCOL_FLOOR`. Change it by addition only: remove, rename or retype nothing, make no request field newly required, and leave anything added since the floor optional or defaulted. Every change to that wire still moves `PROTOCOL_VERSION`; a change that cannot be made by addition raises `PROTOCOL_FLOOR` deliberately, in the same change, as a decision recorded for it. Code tolerating a side down to the floor looks dead and is not. What a reader is shown names the side to update and never says "version" or "floor". The loopback wire, administration and the Session database are not held: a machine's Client and Server match `PROTOCOL_VERSION` exactly. CI holds the wire to its schema, `crates/shaman-pairing-wire/pairing-wire.json`, built from the types: after changing a type that crosses a Pairing, write it again with `cargo run --locked --bin shaman-pairing-wire -- write` and commit it, give a route a Peer may ask its entry in that crate's `src/pairing.rs` as it is added, and the Capability it takes in `crates/shaman-server/src/serving/peer_access.rs`, or name it there as administration (ADR-0106), and give every enum an answer carries a fallback for a kind it does not know, marked `x-unknown-kinds` and named in that crate's `src/fallbacks.rs`, as its docs say.
- Build using interfaces designed for an eventual plugin architecture based on that of OpenCode.
- User-facing configuration has a surface: Settings are declared in a compile-time schema, pinned by Config Documents under the config root, and edited from the settings panel. A Setting is declared in two halves. Its entry in `SCHEMA`, in `crates/shaman-protocol/src/settings.rs`, holds what every Client reads of it, the group whose tab of that panel presents it included. Its arm of `server_declaration`, in `crates/shaman-server/src/settings.rs`, which the compiler asks for, holds what only the Server needs of it. Promoting a value to a Setting is those two entries, not new machinery — but promote deliberately.
- Shaman runs on Windows, macOS, and Linux, and every change must work on all three — tests included. Gate genuinely
platform-specific behavior with `cfg` so the other platforms keep working, and root path fixtures per platform rather
than assuming POSIX: `Path::is_absolute` is platform-defined, so `/home/user` is a relative path on Windows.
- Every crate, `shaman-thin-client` included, builds and passes its tests on all three; only `ios/`, the iOS app over
that crate, is built on a Mac alone, by the loop in `ios/AGENTS.md`.
- A crate outside the default members is not built by the workspace's checks, so check it by name: `cargo clippy
--locked -p <crate> --all-targets -- -D warnings` and `cargo nextest run --locked --tests -p <crate>`. The desktop app,
`shaman-desktop`, is one; see `crates/shaman-desktop/AGENTS.md`.
- The direct HTTP/3 transport crate, `crates/shaman-quic`, is a workspace default member built and tested with the rest
  of the workspace; its three narrow local patches (`patches/rustls`, `patches/noq-proto`, `patches/noq`) are linked via
  root `Cargo.toml`'s `[patch.crates-io]` beside Rune's git pins (see `docs/quic-dependency-patches.md`).
- Run tests with `cargo nextest run --locked --tests` (skips building examples and reports per-test timings); `cargo test` also works. Tests must not wait out production-scale delays: timing constants (timeouts, backoff, keepalive) are injectable via builders such as `ManagedClientConfig::with_startup_timeout`, `ServerTimings`, and `CodexRuntime::with_interrupt_request_timeout`, so inject millisecond-scale values instead of sleeping. On macOS, `scripts/test-on-ramdisk.sh` runs the same suite faster, with TMPDIR on a RAM disk. Tests reach loopback Servers through `support::loopback_client()` (`runtime::loopback_http_client()` in `crates/shaman-server/src`), which skips the system HTTP proxy lookup that costs `reqwest::Client::new()` most of a second per test process on macOS.
- Keep shared crates (`ring`, `rustls`, `reqwest`, `shaman-*`) warm by staying in the workspace default-members feature
  graph: run binaries, examples, and integration tests from the workspace root with `--bin <name>`, `--example <name>`,
  or `--test <target>` **without `-p`**, e.g. `cargo run --locked --bin shaman-pairing-wire -- check`,
  `cargo nextest run --locked --test integration_forge -E 'test(/^issues_integration::/)'`, or
  `cargo nextest run --locked --test thin_client -E 'test(/^session::/)'` (the thin client against a Server). Using `--test <target>`
  in place of `--tests` builds only that test binary (a nextest `-E` filter alone still builds every test binary) while
  keeping the exact feature set of the full suite.
- The root package is the `shaman` executable, its test stub and the end-to-end tests, and holds no library. The Server,
  the Providers and the command line's commands are `crates/shaman-server`, whose library is named `shaman`; the terminal
  client is `crates/shaman-tui`. The Server's crate never depends on a client's drawing, so an edit to one compiles none
  of the other. Run its unit tests with `cargo nextest run --locked --lib -E 'package(shaman-server)'`.
- Test what the TUI draws and does by itself in `crates/shaman-tui/tests/tui_local`, run with `cargo nextest run --locked
  --test tui_local`: it builds no Server, so an edit to the TUI is tested in seconds. A TUI test that starts a Server goes
  in `tests/tui_served`, part of the root package's `integration_tui`. `tests/support/drawn.rs` is shared by both, so it
  names nothing of the root package.
- `shaman-client-runtime`, `shaman-quic` and `shaman-thin-client` never depend on `shaman-server`, not as a
  dev-dependency either, so their tests build without it. A test of theirs that starts a Server goes in
  `crates/shaman-served-tests`.
- Passing `-p <crate>` (such as `cargo nextest run --locked --tests -p shaman-tui` for TUI unit tests) scopes feature
  unification to that crate and drops workspace features (`getrandom/std`, `schema`, `test-support`), which changes `ring`
  and recompiles the TLS, HTTP, and `shaman-*` stack. Repeat the same `-p <crate>` loop while iterating on that crate,
  and batch checks in order rather than interleaving them: (1) workspace default-members checks, tests, and examples,
  (2) non-default crates (`-p shaman-desktop`), (3) iOS builds (`scripts/build-ios-core.sh`, which runs host
  `uniffi-bindgen-swift` without `SDKROOT`). Leave `SDKROOT` unset, as `shaman-macos-enclave`'s build script finds the
  macOS SDK by itself, and keep `DEVELOPER_DIR` and `RUSTFLAGS` identical across all host Cargo commands: changing
  `SDKROOT` invalidates `ring`, `libsqlite3-sys`, and `shaman-macos-enclave` build scripts and triggers a full workspace
  rebuild.
- Run Clippy and nextest sequentially in the same worktree so they don't compete for Cargo's build directory lock.
  To measure compilation separately from test execution, run `cargo nextest run --locked --tests --no-run --timings`
  and open the HTML report at the path Cargo prints.
- While iterating, and after each review round, run the focused tests of what changed. Run the full suite once, on the
  commit about to land, and again only if its code changes after. Report the commit with the result: a reviewer reads the
  result for the commit under review, and runs focused tests only for what it leaves in doubt.
- Keep ordinary test state in `TMPDIR`. For integration tests that stage executables, app bundles or other large
  fixtures, create temporary directories under `env!("CARGO_TARGET_TMPDIR")` so parallel tests don't fill the macOS
  RAM disk. See `tests/apply_update.rs`.
- When the disk runs short, `scripts/reclaim-build-output.sh` lists the Cargo output of idle worktrees and the simulators
  of checkouts that are gone, and `--delete` deletes them. Use it in place of `cargo clean`, which also deletes the notes,
  evidence and packages kept in `target/`.
- Before changing code in response to a failure, rerun the failing test against the same build. If it fails
  intermittently, compare repeated runs on your change and on the unchanged baseline. Rerun that test alone, not the
  suite: on a loaded machine tests fail on deadlines they otherwise meet.
- Code must pass `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`; CI enforces both on every platform Shaman ships for. The toolchain is pinned in `rust-toolchain.toml`; bump it deliberately.
- Use conventional commits
- A term being defined in our domain docs does not make it a proper noun. Do not capitalise domain terms for that
reason, least of all in text the user reads: the UI says "Moving session" and "Waiting to move", not "Moving Session"
and "Waiting to Move". Capitalise only what ordinary English would: real names (Codex, Copilot, Claude, Shaman) and the
start of a sentence or label.
- Do not make changes to README.md in the repo root. This file is written by humans, for humans.

## Plugins

Use OpenCode's TUI plugin architecture as the reference when designing core UI extension seams. For now, keep named
render slots crate-private with typed context, built-in defaults, deterministic prepend/replace/append composition, and
failure isolation; slots contribute rendered content only, while commands and Session mutation use separate typed
interfaces. Keep transcript projection typed rather than adding a generic row slot so future tool renderers can target
understood Activity types. A plugin loader and public plugin API are deferred, but visual actions should use semantic
command IDs so future plugins and mouse input can invoke the same behavior.

## Agent skills

### Issue tracker

Issues and specs are tracked in GitHub Issues. See `docs/agents/issue-tracker.md`.

### Triage labels

Triage uses the five canonical label names. See `docs/agents/triage-labels.md`.

### Domain docs

Domain documentation uses a single-context layout. See `docs/agents/domain.md`.
