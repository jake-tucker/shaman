# WSL2 as a Linux Server runtime: identity keys, binaries, Pairing and UI seams

Research for #1025 (map #1023, "WSL2 support"). Researched 2026-12-06 against `main` at `4a5d5522` and against the
published release `v0.5.5`. Every repo claim cites a file and line. Every WSL or Linux claim cites a first-party page:
learn.microsoft.com, the `microsoft/WSL` and `microsoft/WSL2-Linux-Kernel` repositories, or distro package trackers.
Inferences are labelled **Inference**, and anything left unconfirmed is labelled **Unverified**.

## Summary

| Area | What happens today inside WSL2 | What WSL support needs |
|---|---|---|
| Identity key | A release build finds no `/dev/tpmrm0` and, by default, no Secret Service. It makes **no key** and does not fall back silently. Serving, Invites and Relay Logins fail with `IdentityKeyUnavailable` until the user opts in to the `file` tier per machine. | A setup flow has to show that opt-in, and its risk, to the user. The opt-in itself already exists: `shaman server identity allow-software file`, `/v1/server/identity/fallback`, and the TUI modal. |
| Binaries | Only `x86_64`/`aarch64-unknown-linux-gnu` (glibc) are published, built natively on `ubuntu-24.04`. The real glibc floor of `v0.5.5` is **2.34 on x86_64** and **2.39 on aarch64**. There is no musl build, so Alpine is refused. | A glibc preflight, because `install.sh` checks none. Install with `install.sh` (SHA-256 only) inside the distro, after which the Server inside WSL updates itself through the Ed25519-signed manifest. |
| Serving / Pairing | Serving binds `[::]:7777`. Pinned-key TLS does not depend on the address dialled. **Loopback is never offered as a Way.** A Remote's Ways are fixed by its Invite; a redeemer can only reorder them. The NAT IP of WSL changes on every WSL restart (#507). | The Windows side must reach WSL at `localhost:<port>`, which localhost forwarding provides. That needs a Way the Invite does not offer today, and a port other than the Windows Server's 7777. Pair back from WSL to Windows needs a Windows address that WSL can reach. |
| UI / CLI | Only the TUI can pair (`/pair`, `/connect`). The CLI can issue an Invite but cannot redeem one. The desktop app points users to the terminal (`PAIR_HINT`). #1015 keeps non-settings flows out of the settings sheet. | A WSL module with no UI that sits on `Administration`, a shared flow model in `shaman-client-model`, one catalog command, and three thin front ends. |

## 1. Identity key storage inside WSL2 (ADR-0096 / ADR-0097)

### 1.1 What WSL2 provides (official sources)

- **No TPM device.** The WSL kernel *does* build the TPM drivers: `CONFIG_TCG_TPM=y`, `CONFIG_TCG_TIS=y`, `CONFIG_TCG_CRB=y`, with `CONFIG_TCG_VTPM_PROXY` unset. See [config-wsl (x86)](https://github.com/microsoft/WSL2-Linux-Kernel/blob/linux-msft-wsl-6.18.y/arch/x86/configs/config-wsl) and [config-wsl-arm64](https://github.com/microsoft/WSL2-Linux-Kernel/blob/linux-msft-wsl-6.18.y/arch/arm64/configs/config-wsl-arm64). The utility VM is given no virtual TPM, though. The request has been open since 2020-05-07 as [microsoft/WSL#5178 "TPM support in WSL distros"](https://github.com/microsoft/WSL/issues/5178), with users reporting no `/dev/tpm0`; its latest comment (2026-08-29) still reports nothing. [#10777](https://github.com/microsoft/WSL/issues/10777) was closed as a duplicate. The [WSL release notes](https://github.com/microsoft/WSL/releases) up to 3.0.5 (2026-11-03) contain no TPM item. **Inference:** `/dev/tpmrm0` is absent on every WSL2 distro today. Microsoft documents no plan to change that.
- **No Secret Service by default.** The Ubuntu WSL image manifests include `dbus`, `dbus-user-session` and `systemd-sysv`, but no `gnome-keyring`, `keepassxc` or `libsecret`. See the [24.04.5 WSL manifest](https://releases.ubuntu.com/24.04.5/ubuntu-24.04.5-wsl-amd64.manifest) and the [26.04.1 WSL manifest](https://releases.ubuntu.com/26.04.1/ubuntu-26.04.1-wsl-amd64.manifest). So nothing owns `org.freedesktop.secrets`. Users hit this in [WSL#9765](https://github.com/microsoft/WSL/issues/9765) and [WSL#12528](https://github.com/microsoft/WSL/issues/12528). **Unverified** for distros other than Ubuntu.

### 1.2 How the store is chosen (code)

- A build counts as a shipped release when `!cfg!(debug_assertions)` and `CARGO_MANIFEST_DIR` is unset (`this_build_ships`, `src/serving/identity_store.rs:418-420`). `Selection::for_build` (`:438-452`) and `creation()` (`:455-461`) then decide the tier:
  - A release build uses `HardwareFirst`.
  - Debug builds and Cargo runs use `Only(File)`.
  - `SHAMAN_IDENTITY_STORE` forces `Only(store)`, with no cascade.
- `SHAMAN_IDENTITY_STORE` accepts exactly `hardware`, `system` or `file` (`IdentityStoreChoice::from_str`, `crates/shaman-managed-client/src/channel.rs:451-464`). The launcher passes it on as the hidden `--identity-store` flag (`src/main.rs:76-80`), and so does the Keeper (`src/login_start/keeper_command.rs:74-75`).
- On Linux, hardware means `/dev/tpmrm0` through the pure-Rust `tpm2-protocol`, with no tpm2-tss (`Cargo.toml:266-268`; `DEVICE`, `src/serving/hardware/linux.rs:58`). The `system` tier is the Secret Service over pure-Rust `zbus`, with no libdbus (`Cargo.toml:260-265`; `src/serving/identity_store.rs:33-42`). No Cargo feature gates either backend. `[features]` holds only `updater-test-override`, and release builds pass no `--features` (`.github/workflows/build.yml:387`).

### 1.3 The path with no TPM

1. `probe()` opens `/dev/tpmrm0` (`src/serving/hardware/linux.rs:993-1002`). `device_error` (`:322-337`) maps the errors as follows:
   - `ENOENT` becomes `Unavailable(NoHardware("there is no /dev/tpmrm0"))`.
   - `ENODEV`/`ENXIO` become `Unavailable`.
   - `EACCES` becomes the fixable `LinuxTpmPermissionDenied`.
2. `Fallback::of` marks `Unavailable` as `Eligible` for a software tier (`src/serving/identity.rs:616-629`).
3. `make_hardware_first` (`src/serving/identity.rs:1352-1409`) reads `allow_software` from the policy:
   - **`None`:** it returns `fallback_eligible` (`:2102-2123`) and **makes no key**. The tier it offers is `system` only if a probe lookup in the store succeeds within `IDENTITY_STORE_TIMEOUT` = 5 s (`:68`, `:1413-1415`). Otherwise it offers `file`. On WSL with no session bus or no Secret Service, `file` is the expected offer (`src/serving/identity_store/secret_service_store.rs:155-200, 380-397`).
   - **`System`:** it tries the Secret Service and never downgrades to `file` on its own (`store_refused_fallback`).
   - **`File`:** it makes the key and logs a warning (`:1397-1406`).
4. The user-facing text comes from `fallback_eligible` plus `NO_HARDWARE_HINT` (`src/serving/hardware.rs:267-274`). It asks the user to "give this virtual machine or container a TPM at /dev/tpmrm0", or to run `shaman server identity allow-software file`. Nothing in this path mentions WSL by name.
5. Serving fetches the key lazily. `start_serving` calls `self.identity().await?` (`src/serving.rs:1371`). On failure, `adopt_held` records the settings as unstarted with `ListenerState::Failed` (`:1338-1352`), and the Server **keeps running** after logging "could not adopt Serving settings at startup" (`src/server.rs:2009-2012`). `issue_invite` retries (`src/serving.rs:975-994`), and `identity_failure` maps the error to `SessionErrorCode::IdentityKeyUnavailable` (`:3335-3344`). A Relay Login fails in the same way (`src/relays.rs:209, 325`).

### 1.4 Opt-in surfaces that already exist

- **Policy file:** `data_dir/server-identity-policy.json` (`POLICY_FILE`, `src/serving/identity_policy.rs:17, 86`). It holds `allow_software: "system"|"file"` and `dismissed_software_notice_fingerprint`, is read with `#[serde(default)]`, and keeps unknown fields. It is written atomically at mode `0600` by `replace_private_file` (`crates/shaman-private-files/src/lib.rs`). ADR-0096 keeps it machine-local and deliberately **not** a Setting, so a synced dotfile never downgrades another machine (`docs/adr/0096-…md:9, 16`). On Linux, `data_dir` is `${XDG_DATA_HOME:-~/.local/share}/shaman` per Channel (`crates/shaman-managed-client/src/lib.rs:173-178`). Inside WSL that is the distro's own filesystem, separate from the Windows Server's.
- **CLI:** `shaman server identity status [--json] | allow-software <system|file> | require-hardware | rotate --yes | reset --yes` (`src/cli/identity.rs:30-68`). Before opting in to `file` it prints a warning about the plaintext key on disk (`:269-282`). `allow_software` writes the policy and then calls `retry_unstarted_serving` (`src/identity_admin.rs:362-371`).
- **TUI:** a `FallbackEligible` error opens "Hardware identity is unavailable", with focus starting on Cancel and the button "Use owner-only file". Confirming it allows the tier and retries the action that was interrupted (`src/tui/identity_modal.rs:98-99, 397-405`).
- **The key on disk:** `data_dir/server-identity.pk8` (`KEY_FILE`, `src/serving/identity.rs:60`) plus the marker `server-identity.json` with `"kept_in":"file"`.

### 1.5 What the store choice means for Pairings

- The same key signs pinned TLS, Invites and Relay proofs (`crates/shaman-pairing/src/lib.rs:79-116`; `src/relays.rs:207-209`). Changing the key ends every Pairing and Relay Login (`src/identity_admin.rs:1-12, 399-449`).
- `move_from_file` (`src/serving/identity.rs:1200-1229`) retries a byte-for-byte move from `file` to the Secret Service on each load of a release build, unless the policy is `file`. A move keeps the identity, but inside WSL it fails and only logs. Opting in to `file` explicitly stops these attempts.
- `rotate`/`reset` on a release build insist on hardware (`make_replacement`, `src/serving/identity.rs:736-819`), so `rotate` fails inside WSL while no TPM exists.
- **Consequence for WSL setup:** ADR-0096 forbids falling back silently (`docs/adr/0096-…md:7`). A "one-click" flow may run `shaman server identity allow-software file` inside the distro only after the user has seen the `file` risk text. That makes it an explicit step inside the flow. Linux on real hardware is still unvalidated (`docs/validation/0987-hardware-identity.md:54-67`).

## 2. Linux binary delivery, compatibility and updates

### 2.1 Release targets

- The only Linux builds are `x86_64-unknown-linux-gnu` on `ubuntu-24.04` and `aarch64-unknown-linux-gnu` on `ubuntu-24.04-arm` (`.github/workflows/build.yml:179-180`). The same list is pinned in `crates/shaman-release-manifest/src/targets.rs:17-43`, and a test holds it against the workflows. There is no musl target, and no cross, zigbuild, manylinux or `crt-static` anywhere in `.github/`, `scripts/`, `Cargo.toml` or `.cargo/`.
- The asset is `shaman-<tag>-<triple>.tar.gz`, holding `shaman-<tag>-<triple>/{shaman,README.md}`, plus a `.sha256` file and build-provenance attestations (`build.yml:208-209, 515-539`). The desktop build is `shaman-desktop-<tag>-<triple>.tar.gz` (`targets.rs:51-58`). `gh release view v0.5.5` lists both Linux triples for both products, plus `manifest.json`, `manifest.json.sig` and `release-notes.json`.
- **Real dynamic dependencies, read from the `v0.5.5` binaries with `objdump -p`:** `libgcc_s.so.1`, `libm.so.6` and `libc.so.6`, plus `ld-linux-aarch64.so.1` on aarch64. There is no libssl, libdbus or tss2. TLS is rustls (`Cargo.toml:148, 153`), and SQLite is bundled (`Cargo.toml:136`). The `libssl-dev` step in `build.yml:270-275` looks stale, since `Cargo.lock` has no `openssl-sys` or `native-tls`.

### 2.2 The glibc floor, measured

Measured with `objdump -p` (Version References; flag `0x02` is `VER_FLG_WEAK`) and `objdump -T` on the published `v0.5.5` assets:

| Asset | Highest *required* glibc version | Weak-only references | Effective floor |
|---|---|---|---|
| `x86_64-unknown-linux-gnu` | `GLIBC_2.34` (`__libc_start_main`, `pthread_*`, `dlsym`) | `GLIBC_2.39` flagged `0x02` (weak `pidfd_spawnp`, `pidfd_getpid`) | **glibc ≥ 2.34** |
| `aarch64-unknown-linux-gnu` | `GLIBC_2.39`, flagged `0x00` (not weak), even though the two symbols are weak | n/a | **glibc ≥ 2.39** |

**Inference:** ld.so rejects a binary whose non-weak version need is missing ("version `GLIBC_2.39' not found"). That makes the aarch64 asset's real floor 2.39. The difference between the two architectures comes from the linker on each runner, not from Shaman's code.

Compared with the distros `wsl --list --online` offers, as listed in Microsoft's [DistributionInfo.json](https://raw.githubusercontent.com/microsoft/WSL/master/distributions/DistributionInfo.json):

| Distro (WSL catalog) | glibc | x86_64 (≥2.34) | aarch64 (≥2.39) | Source |
|---|---|---|---|---|
| Ubuntu 26.04 (`Ubuntu` default) | 2.43 | ✅ | ✅ | [packages.ubuntu.com/resolute/libc6](https://packages.ubuntu.com/resolute/libc6) |
| Ubuntu 24.04 | 2.39 | ✅ | ✅ | [packages.ubuntu.com/noble-updates/libc6](https://packages.ubuntu.com/noble-updates/libc6) |
| Ubuntu 22.04 | 2.35 | ✅ | ❌ | [packages.ubuntu.com/jammy/libc6](https://packages.ubuntu.com/jammy/libc6) |
| Ubuntu 20.04 (still listed) | 2.31 (**Unverified**) | ❌ | ❌ | n/a |
| Debian 13 / 12 | 2.41 / 2.36 | ✅ / ✅ | ✅ / ❌ | [trixie](https://packages.debian.org/trixie/libc6), [bookworm](https://packages.debian.org/bookworm/libc6) |
| Fedora 45 / 44 | 2.44 / 2.43 | ✅ | ✅ | [packages.fedoraproject.org glibc](https://packages.fedoraproject.org/pkgs/glibc/glibc/) |
| Arch (x86_64 only in the catalog) | 2.44 | ✅ | n/a | [archlinux.org glibc](https://archlinux.org/packages/core/x86_64/glibc/) |
| openSUSE Tumbleweed / Leap 16.x | 2.44 / 2.40 | ✅ | ✅ | [download.opensuse.org](https://download.opensuse.org/distribution/leap/16.1/repo/oss/x86_64/) |
| AlmaLinux 10 / 9 / 8 | 2.39 / 2.34 / 2.28 | ✅ / ✅ / ❌ | ✅ / ❌ / ❌ | [repo.almalinux.org](https://repo.almalinux.org/almalinux/10/BaseOS/x86_64/os/Packages/) |
| Alpine (not in the catalog, but installable) | musl | ❌ | ❌ | needs `gcompat` or a glibc chroot, per the [Alpine wiki](https://wiki.alpinelinux.org/wiki/Running_glibc_programs) |

WSL supports x64 and Arm64 hosts ([WSL FAQ](https://learn.microsoft.com/en-us/windows/wsl/faq)). Arm64 guests report `aarch64`, so the aarch64 floor matters on Windows on ARM.

### 2.3 `scripts/install.sh`

- It detects the OS with `uname -s` and the architecture with `uname -m`. It refuses musl by matching `ldd --version` against `musl` (`scripts/install.sh:74-100`). It does **not** check the glibc version, so on Ubuntu 22.04 arm64, Debian 12 arm64 or Ubuntu 20.04 the binary installs and then fails in the loader. **Inference** from the floors above.
- It finds the tag through the redirect from `releases/latest`, or takes `SHAMAN_VERSION` (`:103-107, 360-371`). It verifies the download with **SHA-256 only** (`:477-482, 520-523`). That is deliberate: per ADR-0098:27 the install scripts "stay independent `.sha256`-verified fresh/recovery installers".
- It installs to `${SHAMAN_INSTALL_DIR:-$HOME/.local/bin}/shaman` with an atomic `mv -f` (`:356, 557-563`). It stops a running Server with `shaman server stop` after asking (`:496-555`). It amends `PATH` in rc files (`:310-342`). `SHAMAN_YES=1` answers its prompts for an unattended run (`:10, 68, 503`), except the question at `:409`. Nothing in it mentions WSL.
- `scripts/install.ps1` is Windows-only. It throws "On Linux and macOS, use install.sh." (`:27-29`), maps only `*-pc-windows-msvc` (`:49-57`), and never calls `wsl.exe`.

### 2.4 Live updates (ADR-0098/0099/0100)

- **Discovery:** a `HEAD` on `releases/latest` without following redirects. Only when the release is newer does it fetch `manifest.json` (≤256 KB) and `manifest.json.sig` (≤16 KB) (`src/updater.rs:210-227`; `src/updater/fetch.rs:116-158`).
- **Verification:** an Ed25519 signature (`ring`) over `b"shaman-release-manifest-v1\n" || bytes`, checked *before* parsing (`crates/shaman-release-manifest/src/signature.rs:20`; `src/updater.rs:252-254`). The keys are compiled into `EMBEDDED_PUBLIC_KEYS`, a primary and a backup (`crates/shaman-release-manifest/src/keys.rs:19-29`). The manifest lists `artifacts.{bare,desktop}[triple] = {filename, sha256, size, archive}` (`manifest.rs:59-120`), selected by the compiled-in `TARGET_TRIPLE` (`build.rs:37`; `src/updater.rs:307-319`). A download is checked against the pinned size and SHA-256 (`fetch.rs:221-280`).
- **Eligibility:**
  - The build must be stable-track (`SHAMAN_RELEASE_TRACK=stable` is set only for tagged builds, `build.yml:368-377`; `access.rs:283-299`).
  - The Channel must be `Channel::RELEASE` (`src/server/updates.rs:86-88, 301`).
  - The install path must be lasting, not externally managed and writable (`src/updater/install.rs:262-284`).
  - `~/.local/bin` inside WSL passes all three.
- **Apply:** the running binary spawns `shaman __apply-update --handoff <path>` (`src/updater.rs:617-633`) in its own process group (`crates/shaman-managed-client/src/apply_helper.rs:10-23`). It takes `<state_dir>/server.lock` (`src/updater/apply.rs:938-960`). Then it stages the new binary, stops the Server, checkpoints and copies the database, swaps by `rename(2)` keeping `.prev` copies, relaunches `__server`, and polls `/health` for the expected build identity, rolling back if that fails (`apply.rs:1-27, 517-542, 706-733, 786-841`; ADR-0100:15). It assumes no service manager. `shaman update` also runs standalone when no Server is up (`src/cli/update.rs:14, 129`; `apply.rs:20-21`).
- **WSL lifecycle:** systemd units do **not** keep WSL alive. The VM shuts down when idle: `instanceIdleTimeout` defaults to 15 s and `vmIdleTimeout` to 60 s ([systemd page](https://learn.microsoft.com/en-us/windows/wsl/systemd), [wsl-config](https://learn.microsoft.com/en-us/windows/wsl/wsl-config), [FAQ](https://learn.microsoft.com/en-us/windows/wsl/faq)). **Inference:** an update applying inside WSL can be cut off by an idle shutdown in the middle of the apply. The rollback at `/health` and the `.prev` copies limit the damage, but nothing in the repo is designed for this.

### 2.5 How Windows can install or update the Linux binary

- **Install:** `wsl.exe -d <distro> -- sh -c 'curl -fsSL …/install.sh | SHAMAN_YES=1 sh'` reuses the existing installer unchanged. `wsl <cmd>` passes arguments through "without modification" ([basic-commands](https://learn.microsoft.com/en-us/windows/wsl/basic-commands)). The `--`/`-e` form appears only in `wsl --help` (**Unverified** in the docs). A WSL module should run a glibc preflight first, using `ldd --version` or `getconf GNU_LIBC_VERSION`, to give a clear refusal.
- **A stronger alternative:** have the Windows process fetch and Ed25519-verify `manifest.json` with `shaman-release-manifest`, the same code `shaman update` uses. It would then hand the `artifacts.bare["<linux triple>"]` file to the distro, either through `\\wsl.localhost\<distro>\…` ([filesystems](https://learn.microsoft.com/en-us/windows/wsl/filesystems)) or by piping into `wsl.exe`. That gets signed-manifest trust without changing `install.sh`.
- **After the install:** the Linux Server inside WSL updates itself through §2.4. Nothing on the Windows side needs to drive updates.
- **Parsing `wsl.exe`:** its own output (`-l -v`, `--list --quiet`) is UTF-16LE unless `WSL_UTF8=1` is set ([WSL 0.64.0 notes](https://github.com/microsoft/WSL/releases/tag/0.64.0); [WSL#4607](https://github.com/microsoft/WSL/issues/4607)). Output from Linux commands run through it is the command's own bytes.

## 3. Login start, Serving, Pairing, pair back and the wire

### 3.1 Login start

- A Linux build always picks systemd (`Platform::current`, `src/login_start/service_manager.rs:34-44`). It writes the user unit `~/.config/systemd/user/shaman-server-<channel>.service` with `Type=simple`, `ExecStart=<keeper> __keep-server …`, `KillMode=process` and `WantedBy=default.target`, and no `Restart=` (`src/login_start/systemd.rs:39-41, 76-111`).
- With no systemd user instance, `register` fails cleanly. It says "this machine has no systemd user instance to register it with … Nothing was registered", and its module docs name "WSL without systemd" (`src/login_start/systemd.rs:10-12, 131-161`).
- **The WSL facts:** systemd is on by default only for the current Ubuntu installed by `wsl --install`. Other distros need `[boot] systemd=true` in `/etc/wsl.conf` ([systemd page](https://learn.microsoft.com/en-us/windows/wsl/systemd); `systemd` defaults to `false` in [wsl-config](https://learn.microsoft.com/en-us/windows/wsl/wsl-config)). Even with systemd on, the unit starts only when the distro boots, and the VM idles out unless a Windows process holds it open or `.wslconfig` sets `vmIdleTimeout=-1` ([WSL#10138](https://github.com/microsoft/WSL/issues/10138)). WSL Settings added a "keep VM alive" toggle in 2.9.8 ([WSL#41109](https://github.com/microsoft/WSL/pull/41109)). `user@.service` can be killed when WSL's session closes, even with linger on ([WSL#41873](https://github.com/microsoft/WSL/issues/41873)).
- **Inference:** a WSL Remote is better started on demand from Windows (`wsl.exe -d <distro> -- shaman server start`, which also keeps the VM alive while it runs) than through the distro's Login start.

### 3.2 Serving

- `ServingSettings { enabled, listener, port, bind_address, relays }` defaults to `enabled:false`, `listener:true`, `port:7777` and `bind_address:[::]` (`crates/shaman-protocol/src/lib.rs:2657-2671, 3395-3407`). The Setting keys are `serving.*` (`crates/shaman-protocol/src/settings.rs:77-81`). The bind is dual-stack (`set_only_v6(false)`) (`src/serving.rs:1428, 1951-1976`). The machine's own Clients use a separate loopback API listener on `127.0.0.1:0` (`src/server.rs:1906`; `src/server/connections.rs`).
- The Pairing transport uses pinned-key mutual TLS against the fixed name `SERVING_IDENTITY_NAME` (`crates/shaman-pairing/src/client.rs:1022`; `PinnedPeers`, `src/serving.rs:3223`). **Trust does not depend on the dialled address**, so a Way that is `127.0.0.1:<port>` reached through WSL localhost forwarding authenticates like any other.
- **WSL networking ([networking](https://learn.microsoft.com/en-us/windows/wsl/networking), [wsl-config](https://learn.microsoft.com/en-us/windows/wsl/wsl-config)):**
  - NAT is the default. `localhostForwarding=true` (the default) makes WSL ports "bound to wildcard or localhost … connectable from the host via `localhost:port`".
  - Mirrored mode (Windows 11 22H2+) shares `127.0.0.1` in both directions but not `::1`.
  - The NAT IP of WSL comes from `wsl.exe -d <D> hostname -I` and changes when WSL restarts.
  - Since 3.0.2, a dual-stack `[::]` listener reached through localhost had about 40 ms extra latency per request ([WSL#42252](https://github.com/microsoft/WSL/issues/42252), closed 2026-11-17).
- **Port clash (Inference from the defaults above):** the Windows Server also binds `[::]:7777`, so Windows' `localhost:7777` answers with the Windows Server. A Remote dialled there would fail the key pin. A WSL Server therefore needs a different `serving.port`.

### 3.3 The Way enum and wire rules

- `Way` is `Direct(SocketAddr)` (an IP and port, no hostnames), `Relay(String)`, or `#[serde(other)] Unknown`. It is marked `x-unknown-kinds = "tolerated"` (`crates/shaman-protocol/src/lib.rs:2885-2908`) and registered in `crates/shaman-pairing-wire/src/fallbacks.rs`.
- `PROTOCOL_VERSION = 137` and `PROTOCOL_FLOOR = 136` (`crates/shaman-protocol/src/lib.rs:96, 105`).
- An older side drops `Unknown` Ways and refuses an Invite only if *every* Way is unknown (`crates/shaman-pairing/src/lib.rs:1041-1050`). Unknown Ways are never dialled (`client.rs:252, 1074-1080`).
- **Adding a Way kind** (for example a "host-forwarded localhost" or hostname kind) is allowed by addition, per ADR-0078 and AGENTS.md:
  - Add the variant before `Unknown`.
  - Bump `PROTOCOL_VERSION` (not the floor).
  - Rewrite `pairing-wire.json` with `cargo run -p shaman-pairing-wire -- write`.
  - Update the exhaustive matches.
  - Make sure every Invite carrying the new kind also carries an ordinary Way. ADR-0078: "a new kind is therefore never the only carrier of a change".

### 3.4 Which addresses an Invite offers, and what a Remote stores

- `listened_ways` (`src/serving/pair_back.rs:1388-1408`) expands an unspecified bind into `machine_addresses` (`src/serving.rs:327-353`), filtered by `offerable_ip` (`:322-324`, `!is_loopback && !is_unspecified && !is_multicast`) and capped at `MOST_DIRECT_WAYS` = 16. **Loopback is offered only in tests** (`offers_loopback`, `src/server.rs:332-335, 643`). `shaman serve invite` has `--no-addresses|--no-relays|--relay|--json|--qr` but no way to add an address (`src/cli.rs:126-178`).
- `remotes.json` (`REMOTES_FILE`, `crates/shaman-pairing/src/redeemer.rs:57`) stores `StoredRemote { Remote{name, fingerprint, ways, status, icon?}, public_key, answered, offer?, uncommitted? }` with `deny_unknown_fields` (`redeemer.rs:1960-1983`). `peers.json` (`src/serving.rs:130-131`) stores `StoredPeer { id, public_key, name, offer? }` (`:554-567`). Both live in the Channel's `data_dir` and are not held to compatibility; only the Pairing wire is.
- **Redeemers cannot add Ways.** `ordered_ways` accepts only a permutation of what the Invite offered (`redeemer.rs:2238-2253`), and the Remote routes cover only icon, name, health and delete (`src/server.rs:3747-3753`). Only Relay Ways are refreshed later (`redeemer.rs:2108`).
- **The consequence for WSL.** An Invite issued inside WSL offers the distro's NAT `eth0` address (and possibly `docker0` or link-local addresses, see #648), never `127.0.0.1:<port>`. That `eth0` address goes stale on the next WSL restart. There are three options:
  - (a) Let a WSL-aware redeemer on Windows add a loopback `Direct` Way. That is local administration, not the held wire.
  - (b) Let a Server that knows it runs under WSL offer loopback.
  - (c) Add a new Way kind additively.

  Option (a) changes only `RedeemInviteRequest`/`ordered_ways`, which travel on the loopback wire that is not held. **Inference.**

### 3.5 Offer to pair back

- `RedeemInviteRequest.pair_back: bool` (`crates/shaman-protocol/src/lib.rs:3196-3203`) is set from the TUI draft (`src/tui/connect_overlay.rs:996`). `PairBack::new_offer` (`src/serving/pair_back.rs:471-502`) offers the *redeemer's* own `listened_ways` and Relays (`offerable_ways`, `:509-533`). It refuses with `ServingOff` or `NoWay` when there is nothing to offer. `meet` and `issue_bound_invite` (`:736-849`) send an Invite bound to the key, and the other side's `redeem_offered` (`:1100-1175`) dials those Ways.
- **For WSL to pair back to Windows**, the WSL Server must dial a Windows address:
  - In NAT mode that is the Windows host IP seen from WSL ([networking: "Accessing Windows networking apps from Linux"](https://learn.microsoft.com/en-us/windows/wsl/networking)). Whether the Windows Server lists the vEthernet (WSL) adapter in `machine_addresses`, and whether Windows Firewall admits it, is **Unverified**.
  - In mirrored mode `127.0.0.1` would work, but loopback is never offered, so the same gap as §3.4 applies in reverse.

### 3.6 Related open issues

- **#507 "Peers learn a Serving Server's current direct addresses"** (open, blocked by #494). It would heal stale NAT IPs without a new Invite. That is the general fix for the WSL IP churn.
- **#647 "A Server can hold two Remotes for one Serving Server"** (open). Redeeming checks the name and not the key, so re-pairing WSL to recover from address churn would pile up duplicate Remotes.
- **#648 "Stop /serve offering IPv6 link-local addresses as direct ways"** (open). Inside WSL, link-local and container interfaces crowd the 16-Way cap. The thin client already filters them (`crates/shaman-thin-client/src/pairing.rs:473`).
- **Naming (Unverified):** a WSL distro's hostname defaults to the Windows computer name, and a Peer's name is the hostname up to the first `.` (CONTEXT.md). A WSL Remote or Peer would therefore share the Windows machine's name unless it is renamed.

## 4. UI and CLI surfaces

### 4.1 CLI

- The top-level `CliCommand` (`src/main.rs:32-120`) has `Server` (with `Start`, `Status`, `Stop`, `Install`, `Uninstall` and `Identity`, at `:122-156`), `Relay` (with `List`, `Add`, `Login`, `ServeThrough` and `Remove`, at `src/cli.rs:94-115`), `Serve` (with `Invite` only, at `src/cli.rs:125-133`) and `Update`, plus hidden internal commands.
- **There is no `pair`, `remote` or `connect` command, so the CLI cannot redeem an Invite.** It tells the user to "type it in /pair on the other machine" (`src/cli.rs:919`).
- The handler pattern is `reach_server` → `ManagedClient` call → `EXIT_STATUSES` (`src/cli.rs:48, 183, 201`).
- **Seam:** a `Remote { RemoteCommand }` group next to `Relay`/`Serve`, with `Add { --wsl [distro] }` that follows `cli::relay`. A separate `shaman wsl …` group is worth adding only for actions that are purely about WSL, such as install, start and status inside a distro.

### 4.2 TUI `/connect` and `/pair`

- `ConnectOverlayState` (`src/tui/connect_overlay.rs:98-153`) has the states `Loading`, `InviteEntry`, `CodeEntry`, `Fetching`, `Inspecting`, `Confirming`, `Details(ConnectDraft)` (name, Ways, pair back), `Redeeming`, `LoggingIn`, `RemotePicker`, `Removing` and `Accepting`. The flow runs `begin_preview` (`:771`) → `begin_redemption` (`:951`) → `RedeemInviteRequest`.
- The commands come from the shared catalog: `SemanticCommandId::ConnectOpen`/`PairOpen` (`crates/shaman-client-model/src/commands.rs:349-352`) and their descriptors (`commands/catalog.rs:2085-2114`, `only: Some(ClientKind::Tui)`). They are dispatched at `src/tui/state.rs:10647-10656`, and their effects run at `src/tui/event_loop/own.rs:513-535` through `managed.administration()`.
- **Seam:** a WSL entry inside `InviteEntry`, next to `FoundMachines`, that produces the Invite automatically and then joins the existing `Confirming` → `Details` → `Redeeming` path, so the pair-back checkbox comes for free. The fallback modal in `src/tui/identity_modal.rs` already handles the identity opt-in.

### 4.3 Desktop

- The settings sheet is driven entirely by the schema (`crates/shaman-desktop/src/settings.rs:1-12`; `SettingGroup` at `crates/shaman-protocol/src/settings.rs:104-137`). The palette lists the catalog's `ListedCommand`s and dims commands that run only in the terminal (`crates/shaman-desktop/src/palette.rs:1-16`). Onboarding has `Providers`, `Derivation` and `WorkspaceRoots` (`onboarding.rs:73-81`) and talks to `OwnRequest` → `managed.administration()` (`run/own.rs:22-29, 174`).
- **There is no pairing UI.** The sidebar's outlook menu ends with the disabled `PAIR_HINT`, "Pair with another machine from shaman in a terminal" (`crates/shaman-desktop/src/sessions/head.rs:38, 256-297`). `Platform::Windows` is available for gating (`platform.rs:8`). Every new state must be a scene in `SCENES` (`crates/shaman-desktop/AGENTS.md`).
- **Spec #1015** ("desktop settings view parity with the TUI") makes the settings sheet strictly schema-driven, with a fixed rail of `PANEL_GROUPS`. It puts "Non-settings management flows (`/pair`, `/connect`, `/serve`, `/relay` …)" **out of scope**. So a WSL flow does not belong in settings. Only a value that persists would become a `SCHEMA` Setting, and it would then show up automatically.
- **Seam:** a Windows-only active item, "Set up WSL…", replacing or sitting beside `PAIR_HINT`. It would open a dialog scene driven by a new `OwnRequest`. It could also appear as a Windows-only `OnboardingStep`.

### 4.4 A shared seam beneath all three

- `shaman_managed_client::Administration` (`crates/shaman-managed-client/src/administration.rs`) is already shared by the CLI, the TUI and Desktop. It includes `issue_invite` (`:73`), `offer_invite` (`:87`), `fetch_short_invite` (`:107`), `preview_invite` (`:119`), `redeem_invite` (`:131`), `list_remotes` (`:144`) and `remove_remote` (`:168`).
- The pairing *flow state* lives in the root crate under `src/tui/`, which the desktop crate must not depend on (`crates/shaman-desktop/AGENTS.md`).
- `shaman_client_model::provider_management` is the precedent for shared flow logic that has no UI (ADR-0084).
- WSL detection exists only as a private TUI helper: `is_wsl()` checks `WSL_DISTRO_NAME`, `WSL_INTEROP`, or `/proc/version` containing "microsoft"/"wsl" (`src/tui/event_loop/clipboard_reader.rs:285-333`).
- **Recommended layering:**
  1. A module with no UI, such as `shaman-managed-client::wsl` or a new crate added to `desktop.yml`'s `paths`. It would:
     - list distros (`wsl.exe -l -v` parsed as UTF-16, or `WSL_UTF8=1`);
     - check the glibc floor and architecture;
     - install with `install.sh`, or with a payload verified against the manifest;
     - choose a free `serving.port` and turn Serving on;
     - surface the identity opt-in;
     - run `shaman serve invite --json --no-relays` inside the distro;
     - redeem on the Windows side with a loopback Way (§3.4).
  2. A pure flow model in `shaman-client-model` that both the TUI overlay and the Desktop dialog render.
  3. One `SemanticCommandId`, listed so it appears in the desktop palette and enabled on Windows only.
  4. Thin front ends: `shaman remote add --wsl`, a WSL row in `/pair`, and a Desktop dialog.

## Open questions for the map

1. Which loopback Way design? (a) A redeemer-added local Way, (b) a Server that knows it runs in WSL offering loopback, or (c) a new Way kind (additive, with a `PROTOCOL_VERSION` bump).
2. Should a WSL Server be started on demand from Windows, or kept alive through systemd plus `.wslconfig`'s `vmIdleTimeout=-1`?
3. Should the aarch64 glibc floor be lowered to 2.34 to match x86_64 (linker flags or an older runner), or should WSL setup refuse distros below 2.39 on Arm?
4. Should pair back from WSL to Windows rely on the vEthernet host IP, which needs a firewall rule, or wait for mirrored mode or Relays?
