# WSL2 support on Windows (#1034)

Last passed: **not yet performed**, against no release on any platform.

These are the steps for real Windows + WSL2 hardware, plus macOS and native Linux non-regression, for whoever has the
machines to run them. Passing the mandatory Windows 11 x64 section (and the Windows 10 x64 section before claiming
Windows 10 support) is the sign-off for the first release that ships WSL2 support on Windows (Spec #1034, ADR-0103,
ADR-0104). They were written from the spec, the research behind those ADRs, and automated suites that never boot a real
WSL2 utility VM, so no result below has been observed. Replace each `not yet performed` with what was seen, the date,
the OS and WSL versions (`wsl --version`), and the Shaman version(s), and update the line above with the same.

## What automated suites cover vs. what only real hardware shows

What automated suites already cover across Windows, macOS, and Linux:

- **Transport, addressing, and pairing wire**: `crates/shaman-pairing/src/wsl.rs` (`VirtualWslBus`, `Way::Wsl`,
  non-Windows `UnsupportedWslTransport`, Windows `AF_HYPERV` and Linux `AF_VSOCK` typed-error CI probes),
  `src/serving/wsl.rs` (channel-local `data_dir/wsl-serving.json`, deterministic vsock port ranges
  `0x5348_0000..=0x5348_FFFF` and `0x5349_0000..=0x5349_FFFF`), and `crates/shaman-pairing-wire` (additive wire
  compatibility of `PROTOCOL_VERSION` 139 → 143 down to `PROTOCOL_FLOOR` 136 against `HEAD^1`).
- **Parsers, state machines, delivery, and supervision**: `src/wsl/parse.rs` (`wsl.exe` UTF-8/UTF-16LE output,
  `wslinfo --vm-id`, `WSLENV` merging, arch/glibc/musl preflight, legacy inbox WSL detection), `src/wsl/records.rs`
  (`data_dir/wsl-distros.json`), `src/wsl/delivery.rs` (Ed25519/SHA-256 release verification via mock `ReleaseHttp`,
  atomic stdin delivery, dev-channel staging), `src/wsl/supervisor.rs` and `src/wsl/bootstrap.rs` (every bootstrap
  phase, separate WSL2/Windows ADR-0096 identity consent, cancellation, wake-gate transitions, `wsl --shutdown` /
  `manual stop` / `KeyMismatch` / `Revoked`), and `src/wsl/windows.rs` (unignored Windows CI host-discovery and real
  `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` child-termination tests).
- **Real paired-server and Linux process integration**: `tests/server_integration/wsl_transport.rs`,
  `tests/server_integration/wsl_supervisor.rs`, and `tests/server_integration/wsl_bootstrap.rs` (two real Shaman servers
  running pinned-key TLS 1.3 over `VirtualWslBus`, bidirectional pair-back, `VmId` rotation re-bind, and wake-gate vs.
  5s SSE retries); `tests/wsl_helpers.rs` (`__build-info`, `__wsl-keep` handover across replacement/crash/manual stop,
  stdin-only `__wsl-enable-serving` and `__wsl-redeem`, WSL2 `NoHardware` identity hint); `tests/login_start.rs`
  (`wsl2_refuses_server_install_and_still_allows_uninstall`); and `scripts/test-install.sh` (x86_64 glibc ≥ 2.34,
  aarch64 glibc ≥ 2.39, and musl/Alpine preflight).
- **Surfaces and non-Windows gating**: `tests/cli_integration/wsl.rs`, `crates/shaman-client-model/src/wsl/tests.rs`,
  `tests/tui_rendering/wsl.rs`, `crates/shaman-desktop/src/wsl/tests.rs`, `crates/shaman-desktop/tests/server/wsl.rs`,
  and `crates/shaman-desktop/tests/smoke.rs` (8 WSL scenes pictured in light and dark on all 5 GPU runners).

What only real hardware can show is how Windows and the real WSL2 utility VM behave end-to-end: real `AF_HYPERV` ↔
`AF_VSOCK` sockets across NAT (with Windows Defender Firewall enabled on the Public profile and
`localhostForwarding=false`) and Mirrored networking modes, `CREATE_NO_WINDOW` console-flicker suppression under both
Windows Console Host and Windows Terminal, WSL2's 15-second `instanceIdleTimeout` and 60-second VM idle timeout across
`systemd=true` and `systemd=false` distros, real `wsl --shutdown` and `manual stop` transitions, Windows-triggered
Linux self-update and rollback while `__wsl-keep` holds the distro alive, and real platform non-regression. Rows marked
**CI** are observed in `.github/workflows/build.yml` and `.github/workflows/desktop.yml` rather than on a local machine;
record the workflow run.

## When to run it

- **The whole of it** before publishing the first release that ships WSL2 support on Windows (run the
  [Windows 10 x64](#windows-10-x64--required-before-claiming-windows-10-support) table before claiming Windows 10
  support).
- **Again, in part,** for any change that touches Hyper-V/vsock transport (`crates/shaman-pairing/src/wsl.rs`,
  `src/serving/wsl.rs`), WSL2 supervision or wake gate (`src/wsl/supervisor.rs`, `src/wsl/windows.rs`,
  `src/wsl_helpers.rs`), binary delivery/install/preflight (`src/wsl/delivery.rs`, `scripts/install.sh`), update
  delegation or rollback (`src/wsl/bootstrap.rs`, `src/updater.rs`), or the pairing wire
  (`crates/shaman-pairing-wire`): re-run [CI checks](#ci-checks),
  [Live developer smoke tests (`wsl_live`)](#live-developer-smoke-tests-wsl_live), and the affected rows below.
- **Not otherwise.** Unrelated releases rely on CI once `.github/workflows/build.yml` and `.github/workflows/desktop.yml`
  pass.

## CI checks

Observed on the pull request or release candidate runs of `.github/workflows/build.yml` and
`.github/workflows/desktop.yml`.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | **CI**: pairing wire stays additive down to `PROTOCOL_FLOOR` | `Pairing wire` job in `.github/workflows/build.yml` (`cargo run --locked -p shaman-pairing-wire -- check --base "$base"`) passes with `Way::Wsl` and the 4 WSL `UnreachableReason` variants (`PROTOCOL_VERSION` 139 → 143, `PROTOCOL_FLOOR` 136 unchanged) | not yet performed |
| 2 | **CI**: Windows runner probes pass without WSL2 | `Test` step on `windows-2025` and `windows-11-arm` passes `windows_wsl_host_discovery_never_panics_when_wsl_absent`, `kill_on_close_job_terminates_real_child_on_drop`, and `windows_af_hyperv_probe_returns_typed_io_errors_without_panicking` | not yet performed |
| 3 | **CI**: Linux runner probes and WSL helper tests pass | `Test` step on `ubuntu-24.04` and `ubuntu-24.04-arm` passes `linux_af_vsock_probe_returns_typed_io_errors_without_panicking`, all `tests/wsl_helpers.rs` tests, and `wsl2_refuses_server_install_and_still_allows_uninstall` | not yet performed |
| 4 | **CI**: `install.sh` glibc/musl preflight passes | `Install scripts` job in `.github/workflows/build.yml` (`bash scripts/test-install.sh`) passes the `x86_64` glibc ≥ 2.34, `aarch64` glibc ≥ 2.39, and musl/Alpine refusal cases | not yet performed |
| 5 | **CI**: shared crates still build for iOS | `Check the shared crates for iOS` step on `macos-15` in `.github/workflows/build.yml` compiles cleanly for `aarch64-apple-ios` and `aarch64-apple-ios-sim` | not yet performed |
| 6 | **CI**: desktop GPU smoke renders all 8 WSL scenes | `.github/workflows/desktop.yml` passes `the_smoke_pictures_every_surface_of_wsl` and `every_scene_is_pictured_in_each_form` (light + dark, non-blank PNGs) across all 5 GPU runners (`ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-15`, `windows-2025`, `windows-11-arm`) | not yet performed |

## Live developer smoke tests (`wsl_live`)

Run on a real Windows 10 or Windows 11 machine with Store/MSI WSL2 (`wsl --version` succeeds) and at least one installed
WSL2 distro containing `python3`:

```powershell
cargo nextest run --run-ignored only -E 'test(wsl_live)'
```

Set `SHAMAN_WSL_LIVE_DISTRO=<name>` to target a specific installed WSL2 distro; otherwise the tests prefer WSL's default
(`*`) WSL2 distro.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | `wsl_live::wsl_live_list_distros_and_query_vm_id` | Passes against a real installed WSL2 distro: `wsl.exe --version`, `wsl.exe --list --verbose`, `wslinfo --vm-id` (non-nil `VmId`), and `wsl.exe --list --running --quiet` all parse cleanly | not yet performed |
| 2 | `wsl_live::wsl_live_bidirectional_af_hyperv_af_vsock_pinned_key_tls13_handshake` | Passes both directions (`Windows AF_HYPERV → WSL2 AF_VSOCK` and `WSL2 AF_VSOCK → Windows AF_HYPERV`) over mutual pinned-key TLS 1.3 using `shaman_tls::tls13_provider()` against a temporary `python3` helper in WSL2, leaving no temp files behind | not yet performed |
| 3 | `wsl_live::wsl_live_create_no_window_job_object_keepalive_past_idle_timeout` | Passes: `WindowsWslHost::spawn_anchor` (`CREATE_NO_WINDOW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) holds the distro running for 18s (past WSL2's 15s `instanceIdleTimeout`) with zero console window flicker, and dropping `WindowsWslHost` terminates `wsl.exe` promptly via the Job Object | not yet performed |

## Windows 11 x64 — mandatory sign-off

On physical Windows 11 x64 with Store/MSI WSL2 (`wsl --version` succeeds), using an official release build installed as
it ships (`install.ps1` / desktop release archive) unless a row specifies a dev or override build. Have at least two
WSL2 distros available (e.g., `Ubuntu-24.04` with `systemd=true` and `Debian` or a second distro with `systemd=false`),
plus one WSL1 distro and one Alpine/musl (or glibc < 2.34) distro for the refusal checks.

### One-click setup, ADR-0096 consent, zero console flicker, and post-setup guidance

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | Fresh release one-click setup via CLI, TUI, and desktop app | Against a fresh WSL2 distro with no `shaman` installed: verify one-click setup succeeds via (a) `shaman wsl setup` (omitting `[distro]` targets WSL's default `*` distro), (b) TUI `/wsl` (and jumping from `/pair` via `"Set up a WSL2 distro…"`), and (c) desktop app via sidebar "Look into" (`"Set up WSL…"` → `"WSL distros…"`), command palette `/wsl`, and onboarding step 1 escape hatch (`"Using providers in WSL2? Skip local onboarding and set up WSL2"`). Confirm verified binary lands at `$HOME/.local/bin/shaman` (`0755`) without requiring `curl`/`tar` in WSL | not yet performed |
| 2 | ADR-0096 `file` identity consent is explicit, guarded, and separate per server | On a fresh TPM-less WSL2 distro running a release build: (a) CLI `shaman wsl setup <distro>` without `--allow-software-identity` fails cleanly before mutating serving state and prints the risk explanation + exact re-run command; re-running with `--allow-software-identity file` prints the warning to stderr, writes `server-identity-policy.json` in WSL2, and completes; (b) TUI and desktop app pause on the guarded consent modal naming the distro with focus defaulting to Cancel — cancelling leaves WSL2 serving config untouched, confirming completes setup; (c) re-running setup on an already-keyed distro skips the prompt; (d) on a TPM-less Windows host, Windows's own identity consent appears separately from WSL2's | not yet performed |
| 3 | Zero console window flicker (Console Host and Windows Terminal) | Record the screen while running WSL discovery, one-click setup, background `VmId` polling, lazy wake, and update from the desktop app — once with **Windows Console Host** and once with **Windows Terminal** as the default terminal application (`Settings > System > For developers > Terminal`): no console window flashes, however briefly | not yet performed |
| 4 | Post-setup onboarding and `PATH` guidance | On a freshly set up distro with zero enabled providers and `$HOME/.local/bin` absent from login `PATH`: confirm Shaman does **not** edit `.profile`/`.bashrc`/`.zshrc` silently, shows next-step onboarding guidance (`wsl -d <distro> -- ~/.local/bin/shaman` or `wsl -d <distro> -- shaman`) and a copyable `PATH` hint beside `"Switch outlook to <name>"` and `"Done"`. Verify `shaman wsl setup --update-path` appends to the login profile only when requested. After enabling ≥1 provider inside WSL2 and re-checking/re-running handoff, confirm `"Switch outlook to <name>"` is the primary action | not yet performed |

### Bidirectional transport and pair-back (NAT and Mirrored modes)

| # | Check | How | Result |
| --- | --- | --- | --- |
| 5 | Bidirectional pair-back in NAT mode with Defender Public firewall and `localhostForwarding=false` | In default NAT mode, set `localhostForwarding=false` under `[wsl2]` in `%USERPROFILE%\.wslconfig`, run `wsl --shutdown`, confirm **Windows Defender Firewall is enabled on the Public profile** (no custom Shaman firewall rule, unelevated user), and complete setup: both Windows → WSL2 and WSL2 → Windows (`windows` remote inside WSL2) connect over `AF_HYPERV` ↔ `AF_VSOCK` with zero elevation or firewall prompt, Windows LAN (`serving.listener`) and relays stay untouched, and a WSL2 agent/broker tool reaches Windows workspaces | not yet performed |
| 6 | Bidirectional pair-back in Mirrored mode | Set `networkingMode=mirrored` under `[wsl2]` in `%USERPROFILE%\.wslconfig`, run `wsl --shutdown`, and verify Windows → WSL2 and WSL2 → Windows (`windows`) both connect and stream sessions cleanly over `AF_HYPERV` ↔ `AF_VSOCK` | not yet performed |
| 7 | `--no-pair-back` opt-out and independent `shaman wsl pair-back` | Run `shaman wsl setup <distro> --no-pair-back` (and verify the UI pair-back opt-out toggle): Windows → WSL2 pairing succeeds with no `windows` remote created in WSL2. Then run `shaman wsl pair-back <distro>` (or UI `Pair back`): reverse pairing completes cleanly and WSL2 can reach Windows | not yet performed |

### Multi-distro concurrency and unsupported-distro refusal

| # | Check | How | Result |
| --- | --- | --- | --- |
| 8 | Multi-distro concurrency (2+ distros) | Configure two WSL2 distros concurrently (e.g., `Ubuntu-24.04` and `Debian`): `data_dir/wsl-distros.json` records distinct vsock ports in `0x5348_0000..=0x5348_FFFF`, both remotes stay reachable simultaneously, switching outlook and running sessions in both works without port or remote-name collisions | not yet performed |
| 9 | WSL1 distro rejection | With a WSL1 distro present (`wsl --set-version <distro> 1`): `/wsl` and `shaman wsl list` show it as unsupported (`UnsupportedWsl1`) with `wsl --set-version <distro> 2` guidance, desktop/TUI disable setup on that row, and `shaman wsl setup <wsl1-distro>` (and default-distro `shaman wsl setup` when WSL1 is default) refuses cleanly | not yet performed |
| 10 | Alpine/musl (or glibc < 2.34) preflight refusal | Run `shaman wsl setup <alpine-or-old-glibc-distro>`: preflight refuses cleanly **before** downloading any release archive, naming the detected libc/version (`musl` or `glibc < 2.34`) and minimum supported floor (`glibc >= 2.34`). Running `scripts/install.sh` directly inside that distro refuses with the same preflight check | not yet performed |

### Supervision, idle timeouts, and WSL2 `login start` refusal

| # | Check | How | Result |
| --- | --- | --- | --- |
| 11 | `systemd=true` distro survives 15s and 60s idle timeouts | In a WSL2 distro with `[boot] systemd=true` in `/etc/wsl.conf`: close every WSL terminal window, wait >65 seconds (past both WSL2's 15s `instanceIdleTimeout` and 60s VM idle timeout), and confirm the distro stays `Running` and the Windows client still reaches the remote and sends a prompt cleanly | not yet performed |
| 12 | `systemd=false` distro survives 15s and 60s idle timeouts | Repeat row 11 in a WSL2 distro with `systemd=false` (no systemd): close every WSL terminal window, wait >65 seconds, and confirm `__wsl-keep` keeps the distro `Running` and responsive | not yet performed |
| 13 | `shaman server install` refused inside WSL2 | Inside a WSL2 distro, run `shaman server install`: exits nonzero with actionable guidance explaining that WSL2 service managers neither start at Windows login nor prevent idle shutdown, pointing to Windows-side `shaman server install` + WSL integration. Confirm `shaman server uninstall` still works if a unit file is present | not yet performed |

### Lifecycle, lazy wake, recovery, restart, and removal

| # | Check | How | Result |
| --- | --- | --- | --- |
| 14 | Lazy wake (zero WSL boot at Windows `login start`) | With Windows `login start` installed (`shaman server install`), run `wsl --shutdown`, log out of Windows, and log back in without opening a Shaman client: confirm Windows server is running and `wsl.exe --list --running --quiet` stays empty (no eager WSL2 VM boot). Open Shaman and trigger first demand (Everywhere, switching outlook to the distro, opening a session, or `shaman wsl start <distro>`): the distro wakes lazily and stays anchored | not yet performed |
| 15 | `wsl --shutdown` → `WslDistroStopped` → explicit wake + `VmId` re-bind | While a paired WSL2 distro is running, run `wsl --shutdown` from PowerShell: wait >15 seconds across several 5s SSE retries and confirm the remote reports `WslDistroStopped` (stopped distro copy), `wsl.exe --list --running --quiet` stays empty (no background reboot fight). Then trigger explicit wake ("Try again" on `[unreachable]` or `shaman wsl start <distro>`): distro boots, Windows queries the new `VmId` and re-binds its `AF_HYPERV` listener, and both Windows → WSL2 and WSL2 → Windows reconnect | not yet performed |
| 16 | `manual stop` → `WslServerStopped` → explicit wake or manual WSL restart re-anchor | Inside the running WSL2 distro, run `shaman server stop`: `__wsl-keep` exits cleanly, anchor releases, and Windows reports `WslServerStopped` without waking it on passive retries or Everywhere. Verify (a) explicit wake ("Try again" / `shaman wsl start <distro>`) wakes and re-anchors it, and (b) after a second `shaman server stop`, starting `shaman` manually inside WSL2 lets Windows's zero-wake `VmId` watcher observe the answering remote and re-attach `__wsl-keep` | not yet performed |
| 17 | Windows server restart preserves an in-flight WSL2 turn | Start a long-running turn in a WSL2 session from Windows, then restart the Windows server (via the TUI/desktop "Restart server" action, or `shaman server stop` followed by `shaman server start`): Windows drops only its Job Object anchor (never sends `manual stop` into WSL2), restarts in <15s, re-anchors on reconnect, and the in-flight WSL2 turn finishes without interruption | not yet performed |
| 18 | Non-destructive `remove` | Remove a configured WSL2 remote via `shaman wsl remove <distro>`, `/connect`, or the WSL UI `Remove` confirmation (focus defaults to Cancel): Windows pairing ends, `wsl.exe` anchor terminates, and `data_dir/wsl-distros.json` drops the entry, while inside WSL2 `$HOME/.local/bin/shaman`, database/sessions, identity key, `wsl-serving.json`, and any reverse `windows` pairing remain intact | not yet performed |
| 19 | Unregistered and recreated distro (`WslDistroMissing` / `KeyMismatch`) | On a disposable configured WSL2 distro, run `wsl --unregister <distro>`: Windows preserves the pairing (never auto-deletes) and reports `WslDistroMissing` without spawning `wsl.exe -d <missing>`. Re-import/recreate a fresh distro under the same name: explicit wake fails fast with `BinaryMissing` (or `KeyMismatch` / `PairingAuthenticationFailed` at the WSL wake boundary if a fresh `shaman` with a new identity key is installed there, while keeping the paired remote `Unavailable` rather than `Revoked`) without silently reinstalling or trusting the new key; explicit `Set up again` confirmation recovers | not yet performed |

### Coordinated updates, forced rollback, and dev-channel isolation

| # | Check | How | Result |
| --- | --- | --- | --- |
| 20 | Windows-triggered update (`shaman update --yes --json`) | With a paired WSL2 distro running an older release version: confirm quiet `update available` badge/indicator appears in `/wsl`, desktop WSL sheet, and `shaman wsl status`. Trigger update via `shaman wsl update <distro> --yes --json` (which delegates to `<recorded_shaman_path> update --yes --json` inside WSL2; also verify unconfirmed `shaman wsl update <distro>` refuses while running or busy, and TUI/desktop `Update` shows a confirmation defaulting to Cancel): Linux `shaman` updates atomically, `__wsl-keep` stays alive across `ShutdownReason::Replacement`, and the remote returns on the new version | not yet performed |
| 21 | Forced rollback via `SHAMAN_TEST_UPDATE_CONFIG` | Using override builds (`--features updater-test-override`, shaped as in [`docs/validation/0996-auto-update.md`](0996-auto-update.md#rolling-back)) with `SHAMAN_TEST_UPDATE_CONFIG` injecting `hang_before_health` and `migrate_then_crash` on the Linux target binary: trigger `shaman wsl update <distro> --yes --json`; confirm Linux rolls back cleanly to the prior binary and database, Windows reports the rollback failure, and `__wsl-keep` survives the rollback with the WSL2 server answering on the old version | not yet performed |
| 22 | Dev-build / non-release `SHAMAN_CHANNEL=wsl-dev-check` isolation and `--binary` staging | With a release install already paired on `release`, run a dev build (`SHAMAN_RELEASE_TRACK` unset) with `SHAMAN_CHANNEL=wsl-dev-check`: (a) without an override or compatible binary, `shaman wsl setup` refuses to silently download a GitHub release and prints developer instructions; (b) `--binary /path/to/target/debug/shaman` (Linux path inside WSL2) runs in place so rebuilding inside WSL2 takes effect on next restart; (c) `--binary C:\path\to\linux-elf` (or `SHAMAN_WSL_BINARY`) stages into `${XDG_DATA_HOME:-$HOME/.local/share}/shaman/wsl-dev-check/bin/shaman`; (d) `release`'s `~/.local/bin/shaman`, `release` pairings, and `release` data stay completely untouched | not yet performed |

## Windows 10 x64 — required before claiming Windows 10 support

On Windows 10 x64 with Store/MSI WSL2 (`wsl --update` applied so `wsl --version` succeeds) in default NAT mode, using
a release build installed as it ships.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | Fresh one-click setup | Fresh WSL2 distro setup succeeds via CLI (`shaman wsl setup`), TUI (`/wsl`), and desktop app, including explicit ADR-0096 `file` identity consent and verified `$HOME/.local/bin/shaman` delivery | not yet performed |
| 2 | Bidirectional `AF_HYPERV` ↔ `AF_VSOCK` in NAT mode | With Windows Defender Firewall enabled on the Public profile and `localhostForwarding=false` in `%USERPROFILE%\.wslconfig`, both Windows → WSL2 and WSL2 → Windows (`windows`) connect cleanly without elevation | not yet performed |
| 3 | Zero console window flicker | Screen recording during discovery, setup, wake, and update shows zero console window flashes with both Windows Console Host and Windows Terminal | not yet performed |
| 4 | `wsl --shutdown` recovery | `wsl --shutdown` surfaces `WslDistroStopped` with no background VM reboot; explicit wake (`shaman wsl start <distro>` / "Try again") boots the distro, re-binds the new `VmId`, and reconnects both directions | not yet performed |
| 5 | Windows-triggered update | `shaman wsl update <distro> --yes --json` atomically updates Linux `shaman` while `__wsl-keep` holds the distro alive across the swap | not yet performed |

## Windows 11 ARM64 (`aarch64`) — best-effort

Best-effort hardware pass on Windows 11 ARM64 (`aarch64-pc-windows-msvc`) with Store/MSI WSL2.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | `aarch64-unknown-linux-gnu` delivery and setup | Fresh one-click setup on an ARM64 WSL2 distro with glibc ≥ 2.39 (e.g., Ubuntu 24.04 ARM64) fetches and verifies `aarch64-unknown-linux-gnu`, installs `$HOME/.local/bin/shaman`, and completes bidirectional `AF_HYPERV` ↔ `AF_VSOCK` pairing | not yet performed |
| 2 | `aarch64` glibc ≥ 2.39 preflight refusal | Attempting setup (or `scripts/install.sh`) on an ARM64 distro with glibc < 2.39 (e.g., Ubuntu 22.04 with glibc 2.35) or Alpine/musl refuses before download, naming the detected libc/version and `glibc >= 2.39` | not yet performed |
| 3 | Live smoke suite on ARM64 | `cargo nextest run --run-ignored only -E 'test(wsl_live)'` passes all 3 smoke tests on Windows 11 ARM64 | not yet performed |

## macOS and native Linux non-regression

On a Mac (Apple Silicon) and a native Linux machine (not inside WSL2) running `systemd --user`.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | WSL UI surfaces are absent | In both TUI and desktop app on macOS and native Linux: `/wsl` does not appear in the command palette or slash completion, the desktop sidebar "Look into" menu shows neither `"Set up WSL…"` nor `"WSL distros…"` (only the existing `PAIR_HINT`), `/pair` has no WSL2 shortcut, and onboarding step 1 shows no WSL2 escape hatch | not yet performed |
| 2 | `shaman wsl` CLI is hidden and exits `1` | `shaman --help` does not list `wsl`; invoking `shaman wsl list` exits with status `1` and prints `shaman wsl is only available on Windows` to stderr without starting or touching a server | not yet performed |
| 3 | Native Linux `shaman server install` is unaffected | On native Linux (outside WSL2), `shaman server install` creates and enables the `systemd --user` login start unit normally and `shaman server status` reports it active | not yet performed |
| 4 | Legacy inbox Windows 10 WSL coverage note | Legacy inbox Windows 10 WSL (`wsl --version` failure → `LegacyInboxWsl` remediation pointing to `wsl --update`) is covered by the automated fake-`wsl.exe` unit and integration suites (`src/wsl/parse.rs`, `src/wsl/bootstrap.rs`, `tests/cli_integration/wsl.rs`, `tests/tui_rendering/wsl.rs`) and does not require a separate unpatched inbox-WSL Windows 10 host | covered by automated suites |
