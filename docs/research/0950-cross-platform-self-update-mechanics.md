# Cross-platform self-update mechanics and updater libraries for Shaman

Research for [#950](https://github.com/jake-tucker/shaman/issues/950), a ticket on Map [#949](https://github.com/jake-tucker/shaman/issues/949) ("Map: cross-platform automated update workflow"), informing decision tickets [#952](https://github.com/jake-tucker/shaman/issues/952), [#953](https://github.com/jake-tucker/shaman/issues/953), and [#954](https://github.com/jake-tucker/shaman/issues/954). Read on 2026-12-03 against Shaman `main` at `7cf9ecac`. Builds on the platform packaging facts established in [#771](https://github.com/jake-tucker/shaman/blob/research/shipping-a-windowed-app/docs/research/0771-shipping-a-windowed-app-from-github-releases.md) rather than repeating them.

How to read this document:

- Every claim links the primary source that owns it: Apple, Microsoft, freedesktop.org, Linux man-pages, systemd documentation, upstream library source code, and Shaman's own ADRs and source files.
- **[inferred]** marks a conclusion drawn from primary sources that none of them states outright.
- **[not determined]** marks behavior that primary documentation alone did not settle and that should be verified on real hardware in a validation pass.

---

## The short answer

1. **Build a lean custom Rust updater instead of adopting an updater framework.** None of `self_update`, `axoupdater`, `self-replace`, Sparkle, Velopack, or Tauri's updater matches Shaman's ADR-0083 architecture (one install carrying `shaman-desktop` and an untouched `shaman` binary in strict `PROTOCOL_VERSION` lockstep, bare `shaman`-only installs, a long-lived Server, a path-registered Keeper, multiple concurrent Clients, and zero OS elevation prompts). Shaman already compiles every building block it needs (`reqwest`, `rustls-platform-verifier`, `flate2`, `tar`, `zip`, `tempfile`, `ring`, `windows-sys`, `libc`) and already has hardened archive extraction (`src/provider/acp_registry/unpack.rs`). Borrow the proven OS primitives from Sparkle (`renamex_np(RENAME_SWAP)`, `futimes`) and `self-replace`/Velopack (NTFS rename-aside + detached helper) directly in ~500–700 lines of platform-gated Rust.
2. **macOS**: Never overwrite files inside a live `Shaman.app` in place (kernel code-signature page cache crashes). Extract a fresh, already-stapled `Shaman.app` from a `ditto`-created `.zip` (faster and far more reliable than mounting `.dmg` via `hdiutil`) on the same volume using `ditto -x -k` (or pure-Rust extraction with `codesign --verify`), swap the bundle atomically via `renamex_np(..., RENAME_SWAP)` (with rename-aside fallback), touch the swapped bundle's mtime with `futimes` to refresh Launch Services and the Dock, leave `~/.local/bin/shaman` and the `LaunchAgent` plist pointing at the unchanged path, quit the old `Shaman.app`, wait for PID exit, and relaunch with `/usr/bin/open`. Watch out for macOS 13+ **App Management** TCC when `shaman` is invoked from a terminal emulator (different responsible-process Team ID): running the swap from `Shaman.app` or a detached `shaman` Server/helper keeps the Team ID identical.
3. **Windows**: Running `.exe` files cannot be overwritten or deleted, **but NTFS allows renaming a running `.exe` within the same volume** without elevation. Rename `shaman.exe` and `shaman-desktop.exe` aside (`*.old.<id>`), move the staged new binaries and `app-icon-256.png` into place, and sweep unlocked `*.old.*` files on subsequent startups (do **not** use `MoveFileExW(..., MOVEFILE_DELAY_UNTIL_REBOOT)`, which requires admin rights, and avoid `self-replace`'s `.CRT$XCV` + `.__selfdelete__.exe` + `cmd.exe` trick). Rename-aside means open TUIs and the Scheduled Task Keeper do **not** need to be force-killed to swap `shaman.exe` on disk. Use a detached helper spawned with `CREATE_NO_WINDOW` (not combined with `DETACHED_PROCESS`) to wait for the old `shaman-desktop.exe` to exit and release its Rune named-pipe single-instance lock before relaunching the new `shaman-desktop.exe`. Unsigned in-app downloads via `reqwest` carry no Mark of the Web (`Zone.Identifier`), avoiding SmartScreen's browser dialog, **but** Windows 11 Smart App Control in Enforcement mode still blocks unsigned binaries outright.
4. **Linux**: Stage new `shaman`, `shaman-desktop`, `ai.shaman.desktop.desktop`, and hicolor icons as hidden siblings in their destination directories (same filesystem) and replace them atomically via `rename(2)` (avoiding `ETXTBSY`), keeping sibling `.prev` backups until commit. Run `update-desktop-database` and `gtk-update-icon-cache` best-effort. The `systemd --user` Keeper (`KillMode=process`, `Restart=no`) continues safely on the old inode and launches the new binary on any future crash or login. Gate in-app updates behind a real write-probe in the install directory plus externally-managed-path detection (distro prefixes, Homebrew, Nix, Snap, Flatpak, Cargo/target builds, read-only mounts).
5. **Rollback**: Combine a **pre-swap smoke check** (`shaman --version` + macOS `codesign --verify`), **sibling `.prev` backups** reversed immediately on any mid-swap error, a **Server `/health` gate** (if the newly swapped Server fails to answer healthy with its new `build_identity`, swap `.prev` back immediately and record the bad version to stop update loops), a **desktop launch sentinel** cleared once the upgraded window attaches to the Server, and a **pre-update SQLite snapshot** so binary rollback cannot be stranded by a forward-only schema migration.

---

## Shaman's architectural constraints

Any updater choice must satisfy constraints already committed in Shaman's ADRs and codebase:

- **One install, one release (ADR-0083, `docs/adr/0083-ship-the-desktop-app-as-a-second-executable-that-carries-and-launches-shaman.md`)**: The loopback wire matches `PROTOCOL_VERSION` exactly and moves frequently. A desktop install carries the exact untouched `shaman` binary of the same release (`Shaman.app/Contents/Helpers/shaman` on macOS, beside `shaman-desktop` on Windows and Linux). Bare `shaman`-only installs also exist (e.g., headless servers, terminal-only users). Both install shapes must update cleanly, and desktop installs must update both executables in lockstep.
- **macOS keychain trust bound to `ai.shaman.cli` (ADR-0050, `docs/adr/0050-keep-the-server-identity-key-in-the-platform-credential-store.md`)**: `shaman` is Developer ID-signed under `ai.shaman.cli` with hardened runtime and notarized; `Shaman.app` is signed under `ai.shaman.desktop` **without `--deep`** (`scripts/package-desktop.sh:383-392`) so `Contents/Helpers/shaman` stays byte-for-byte identical to the bare release and keeps keychain access without prompting after upgrades.
- **Long-lived Server and Replacement vs Manual stop (`CONTEXT.md`, `crates/shaman-managed-client/src/lifecycle.rs`)**: A Server outlives its Clients and owns active Sessions and Provider work. Stopping a Server as a **Replacement** (`ShutdownReason`) hands the Channel on without recording a Manual stop, so attached Clients follow into their reconnect overlay and the Keeper does not treat the handover as a stop or crash.
- **Path-registered Keeper with no service-manager restarts (ADR-0063, `docs/adr/0063-start-a-server-at-login-through-a-keeper-rather-than-a-service-managers-restarts.md`, `src/login_start/`)**: `shaman server install` registers a user-scoped LaunchAgent (`~/Library/LaunchAgents/ai.shaman.server.<channel>.plist`), systemd user unit (`~/.config/systemd/user/shaman-server-<channel>.service` with `KillMode=process`), or Windows Scheduled Task (`InteractiveToken`, `LeastPrivilege`). The Keeper (`shaman __keep-server`) polls the election lock and last-stop record every 5 seconds (`crates/shaman-managed-client/src/keeper.rs:50`) and never compares builds after startup. Keeping the executable's installed path stable across upgrades means registrations remain valid without re-registering.
- **Single-instance desktop lock (`crates/shaman-desktop/src/launch.rs:72`, `crates/shaman-desktop/src/os.rs:902-914`)**: `rune::single_instance(id)` claims a per-user named pipe on Windows and a per-user Unix socket on Linux; on macOS, Launch Services enforces single-instance for `.app` bundles. Launching the upgraded `shaman-desktop` before the old instance has exited causes the new instance to receive `Claim::HeldElsewhere` and exit immediately (`Launch::Leave`).
- **Zero OS elevation prompts**: Per-user installs (`~/Applications` or user-writable `/Applications`, `~/.local/bin`, `%LOCALAPPDATA%\Programs\shaman`) and Login start registrations never ask for `sudo` or UAC. Non-writable installs must fail cleanly with guidance rather than attempting privilege escalation.
- **Existing dependencies (`Cargo.toml`)**: The root package already compiles `reqwest 0.12.23` (with `rustls-tls`, `stream`, `system-proxy`), `rustls-platform-verifier 0.7.1`, `flate2 1.1.9`, `tar 0.4.46`, `zip 9.8.1`, `tempfile 3.21.0`, `ring 0.17.14`, `blake3 1.8.2`, `libc 0.2`, and `windows-sys 0.61.2` (already enabling `Win32_Storage_FileSystem`, `Win32_System_Threading`, `Win32_System_JobObjects`, `Win32_Foundation`). `src/provider/acp_registry/unpack.rs` already implements path-traversal-hardened, symlink-checked, size- and time-bounded `.tar.gz` and `.zip` extraction in pure Rust.

---

## Evaluation of existing updater libraries and frameworks

| Library / framework | Platforms | What it expects / enforces | Fit with Shaman's architecture | Verdict |
| --- | --- | --- | --- | --- |
| **`self_update`** (v1.3.4, [repo](https://github.com/jaemk/self_update)) | macOS, Windows, Linux | Single executable **or** single bundle directory (`bundle_path_in_archive`, `src/update.rs:816-827`) from `.tar.gz`/`.zip`. Uses `self-replace` + `reqwest 0.13` + `zipsign-api`. | Cannot atomically update two sibling binaries + `.desktop`/icons/shortcut on Linux/Windows; no `.dmg`/`ditto` on macOS; Windows `swap_bundle` (`src/update.rs:1872-1952`) stashes running exe in a `tempfile::TempDir` that cannot be deleted while running; duplicates HTTP stack (`reqwest 0.13` vs Shaman's `0.12.23`); no Server/Keeper/Desktop lifecycle coordination. | **Reject** as a dependency. |
| **`axoupdater`** ([repo](https://github.com/axodotdev/axoupdater)) | macOS, Windows, Linux | Coupled to `cargo-dist` JSON install receipts (`src/lib.rs`, `src/receipt.rs`) and runs `cargo-dist`-generated shell/PowerShell installer scripts. | Shaman does not use `cargo-dist` (and `0771` noted `cargo-dist` builds no macOS `.app` or `.dmg`). Re-running external installer scripts loses in-process rollback, progress, and Server/Desktop coordination. | **Reject**. |
| **`self-replace`** (v1.5, [repo](https://github.com/mitsuhiko/self-replace)) | macOS, Windows, Linux | Replaces only `std::env::current_exe()`. On Windows (`src/windows.rs:106-277`), renames `current_exe()`, copies itself to `.__selfdelete__.exe` with `FILE_FLAG_DELETE_ON_CLOSE`, runs a `.CRT$XCV` pre-`main` initializer (which its own comment calls "not allowed by Rust rules"), and spawns `cmd.exe /c exit`. | Only replaces *one* running binary (Shaman has `shaman-desktop.exe` + Server + Keeper + TUIs); `MAX_PATH` limit in `self_delete_on_init`; spawning a self-copied `.exe` + `cmd.exe` is an EDR/Defender false-positive magnet; does not delete the old binary if another `shaman.exe` process holds it open. | **Reject** as a dependency; borrow its NTFS rename-aside insight only. |
| **Sparkle 2.x** ([docs](https://sparkle-project.org/documentation/), [repo](https://github.com/sparkle-project/Sparkle)) | macOS only | Objective-C/Cocoa framework (`Sparkle.framework`), XPC services (`Installer.xpc`, `Downloader.xpc`), Appcast XML feed, EdDSA (`SUPublicEDKey`), `NSApplication`-driven UI lifecycle. | macOS-only (still requires full custom updaters for Windows and Linux); brings Objective-C FFI, nested framework signing, and Appcast XML into a pure-Rust Rune app; cannot update bare `shaman`-only installs or coordinate headless Server/Keeper/TUI updates. | **Reject** as a dependency; **adopt its macOS OS primitives** (`renamex_np(RENAME_SWAP)`, `futimes`, `ditto`). |
| **Velopack** ([docs](https://docs.velopack.io/), [repo](https://github.com/velopack/velopack)) | macOS, Windows, Linux | Successor to Squirrel.Windows. Requires `vpk pack` packaging, `.nupkg` + `releases.<channel>.json`, Windows `current/` + `Update.exe` layout (`%LocalAppData%\{PackId}\current\`), macOS `.pkg`/`.app`, and **Linux `.AppImage`**. | Linux `.AppImage` is explicitly rejected by ADR-0083 because its FUSE mount path does not outlast a run. Windows `current/` + `Update.exe` layout disrupts direct `%LOCALAPPDATA%\Programs\shaman\shaman.exe` `PATH` ergonomics and Keeper path registration unless extra shims are maintained. Adds a second packaging toolchain (`vpk`) and `ureq` + `windows` crate stack alongside Shaman's `reqwest` + `windows-sys`. | **Reject** as a dependency; borrow its detached-helper wait-for-PID pattern on Windows. |
| **`tauri-plugin-updater`** ([docs](https://v2.tauri.app/plugin/updater/)) | macOS, Windows, Linux | Coupled to Tauri v2 runtime. macOS swaps `.app` from `.tar.gz`; Windows executes NSIS/MSI installers via `ShellExecuteW`; Linux targets AppImage/deb/rpm. | Coupled to Tauri; Windows installer path reintroduces NSIS/MSI packaging and potential UAC prompts; Linux targets formats Shaman does not ship. | **Reject**. |
| **Lean custom Rust updater** | macOS, Windows, Linux | Built directly on Shaman's existing crates (`reqwest`, `rustls-platform-verifier`, `ring` / Ed25519, `flate2`, `tar`, `zip`, `tempfile`, `windows-sys`, `libc`) and manifest format (#952). | Matches ADR-0083's dual install shapes (desktop bundle + bare CLI), speaks Shaman's own Server replacement protocol and Keeper model, requires zero duplicate HTTP/TLS/archive dependencies, supports transactional rollback with Server `/health` verification, and keeps total platform-apply code small (~500–700 LOC). | **Recommended**. |

### Real-world Rust desktop reference: Zed (`crates/auto_update`)

Zed (`zed-industries/zed`, [`crates/auto_update/src/auto_update.rs`](https://github.com/zed-industries/zed/blob/main/crates/auto_update/src/auto_update.rs)) is a non-Tauri GPU-rendered Rust desktop app with a bundled CLI that writes its own custom updater rather than using Sparkle, Velopack, or `self_update`:

- On **macOS**, Zed downloads a `.dmg`, mounts it via `hdiutil attach -nobrowse`, and runs `rsync -av --delete` directly into the live `.app` bundle (lines 1200–1250). That works in practice for many users, **but** carries two pitfalls Shaman should avoid: (a) Zed itself had to add a stale-temp-dir sweeper (`cleanup_stale_installer_dirs`, lines 1255–1294) after leaked `.dmg` mounts left temp dirs behind, and (b) overwriting files in place inside a running macOS bundle violates Apple's *Updating Mac Software* guidance on kernel code-signature page caching (detailed below).
- On **Linux**, Zed invokes external `rsync` (requiring users to install `rsync` separately, lines 52–98, 904–910). Shaman already bundles pure-Rust `tar` + `flate2`, so it needs no external `rsync` dependency.
- On **Windows**, Zed delegates to an Inno Setup installer (`/verysilent /update=true`) plus a separate `tools/auto_update_helper.exe` that waits for exit, swaps binaries, and relaunches (lines 1312–1356). Shaman ships no Windows installer (`install.ps1` unpacks a `.zip` to `%LOCALAPPDATA%\Programs\shaman`), so a staged `shaman.exe` helper subcommand gives the same detached-helper benefits without Inno Setup.

---

## macOS mechanics and pitfalls

### 1. Atomic `.app` bundle replacement (and avoiding kernel code-signature crashes)

Apple's [*Updating Mac Software*](https://developer.apple.com/documentation/security/updating_mac_software) documentation explicitly warns against modifying signed binaries in place (truncating/overwriting existing files, as `cp -f` or `rsync` into an existing `.app` can do):

> macOS validates code signatures lazily per memory page and caches signature metadata per vnode in the kernel. Overwriting a signed file in place does not flush that kernel cache, causing intermittent `Code Signature Invalid` (`SIGKILL`) crashes until reboot.

**Required pattern for `Shaman.app`:**

1. Stage the extracted new `Shaman.app` into a hidden sibling directory **in the same parent directory** as the installed bundle (e.g., `/Applications/.Shaman.app.staging.<id>` or `~/Applications/.Shaman.app.staging.<id>`). Staging in the same parent guarantees the swap stays on the same APFS/HFS+ volume and immediately validates write permission before any destructive step.
2. Verify the staged bundle before swapping: confirm `Contents/MacOS/shaman-desktop` and `Contents/Helpers/shaman` exist, run `codesign --verify --deep --strict <staged_app>` (and check `Contents/Helpers/shaman` still carries identifier `ai.shaman.cli`, per ADR-0050 and ADR-0083).
3. **Atomically swap the bundle directory**:
   - Prefer Apple's `renamex_np(staged, target, RENAME_SWAP)` syscall ([`rename(2)` / macOS BSD `renamex_np`](https://developer.apple.com/documentation/foundation/filemanager/1407827-replaceitemat), the exact primitive Sparkle uses in [`SUFileManager.m:360`](https://github.com/sparkle-project/Sparkle/blob/2.x/Sparkle/SUFileManager.m)): on APFS and HFS+ (`VOL_CAP_INT_RENAME_SWAP`), this atomically exchanges `Shaman.app` and `.Shaman.app.staging.<id>` in a single kernel operation, so `Shaman.app` never even briefly ceases to exist and `.Shaman.app.staging.<id>` now holds the complete previous version as an instant rollback backup.
   - Fall back to a two-step same-volume `rename` (`Shaman.app` -> `.Shaman.app.prev.<id>`, then `.Shaman.app.staging.<id>` -> `Shaman.app`, as `scripts/install.sh:546-553` does) on volumes that do not support `RENAME_SWAP` (e.g., network/exFAT volumes, returning `ENOTSUP`).
4. **Preserving `Contents/Helpers/shaman` and `~/.local/bin/shaman`**:
   - Because the entire `Shaman.app` is replaced by the release-signed bundle (where `Contents/Helpers/shaman` was signed as `ai.shaman.cli` untouched before the outer bundle was signed without `--deep`, `scripts/package-desktop.sh:365-402`), the nested helper keeps its exact signature and keychain trust.
   - `~/.local/bin/shaman` is a symlink pointing to `<app_dir>/Shaman.app/Contents/Helpers/shaman` (`scripts/install.sh:564`). Because the bundle path does not change across an in-place swap, the symlink remains valid automatically. Re-verify (and atomically repair via temp-symlink + `rename` if dangling or pointing elsewhere) only if needed.

### 2. `.dmg` vs `.zip` / `.tar.gz` for in-app updates, and `ditto` vs pure-Rust extraction

| Aspect | `.dmg` (current human download) | `ditto`-built `.zip` of stapled `Shaman.app` | `.tar.gz` of stapled `Shaman.app` |
| --- | --- | --- | --- |
| Mounting required | Yes (`hdiutil attach` / `detach`); slower, flaky in CI/load (`package-desktop.sh:418` retries 5×), leaks mounts on crash | No | No |
| Offline notarization ticket | Stapled on both `.dmg` and inner `Shaman.app` | Cannot staple `.zip` itself ([Apple notarization docs](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)), **but** inner `Shaman.app` is already stapled (`Contents/CodeResources`) before zipping (`package-desktop.sh:397`) | Same: inner `Shaman.app` carries stapled `Contents/CodeResources` |
| Human drag-and-drop UX | Best (keep `.dmg` for browser downloads & `install.sh` or manual install) | Secondary (in-app update asset) | Secondary (in-app update asset) |
| Extraction tool | `hdiutil` + `ditto` | `/usr/bin/ditto -x -k` (native macOS) or pure-Rust `zip` | `/usr/bin/tar` or pure-Rust `tar` + `flate2` |

**Recommendation for #952/#954**: Keep `.dmg` for human downloads, and publish a companion **`shaman-desktop-<tag>-aarch64-apple-darwin.zip`** (or `.tar.gz`) built from the *already-stapled* `Shaman.app` via `ditto -c -k --keepParent` (which `scripts/package-desktop.sh:395` already runs for notarization — just re-run after line 397's `xcrun stapler staple "$app"`!). That eliminates `hdiutil` mounting entirely from the in-app updater.

**`ditto` vs pure-Rust extraction on macOS:**

- Apple's [`ditto(1)`](https://keith.github.io/xcode-man-pages/ditto.1.html) preserves symbolic links, POSIX executable modes, HFS metadata, resource forks, and extended attributes by default (Sparkle's packaging docs explicitly recommend `ditto -c -k --sequesterRsrc --keepParent` for macOS app archives).
- Inside `Shaman.app` today (`scripts/package-desktop.sh:361-368`), every entry is a plain file with no symlinks and no resource forks: `Contents/Info.plist`, `Contents/MacOS/shaman-desktop` (`0755`), `Contents/Helpers/shaman` (`0755`), `Contents/Resources/{Assets.car,AppIcon.icns}`, `Contents/_CodeSignature/CodeResources`, and the stapled notarization ticket at `Contents/CodeResources` (which `xcrun stapler` stores as a regular file inside `Contents/`, not an extended attribute).
- Pure-Rust `zip` (or `tar` with `default-features = false`, which strips xattrs per `Cargo.toml:159-161`) *could* unpack today's `Shaman.app` if Unix modes (`0755`) are restored, **but** calling `/usr/bin/ditto -x -k --noqtn <zip> <staging_dir>` on macOS is built into every macOS version, handles future frameworks/symlinks/xattrs automatically, and prevents subtle `codesign` breakage if `Shaman.app` ever adds nested symlinks or frameworks. (If extracting via pure Rust instead to reuse `unpack.rs`'s traversal guards, run `codesign --verify --deep --strict` on the staged bundle as a mandatory gate.)

### 3. Gatekeeper, `com.apple.quarantine`, and App Translocation

- macOS Gatekeeper checks and App Translocation are triggered by the presence of the `com.apple.quarantine` extended attribute ([Apple Gatekeeper and runtime protection](https://support.apple.com/guide/security/gatekeeper-and-runtime-protection-sec5599b66df/web)).
- `com.apple.quarantine` is **not** applied kernel-wide to arbitrary `write(2)` calls; it is applied by applications that opt in via `LSFileQuarantineEnabled` in `Info.plist` (such as Safari, Chrome, Mail, and Finder). Neither `shaman` nor `Shaman.app` sets `LSFileQuarantineEnabled` (`scripts/package-desktop.sh:137-173`). Therefore, an archive downloaded over HTTPS by `reqwest` inside `shaman` or `shaman-desktop` does **not** carry `com.apple.quarantine` **[inferred from Apple's `LSFileQuarantineEnabled` docs; verify on macOS 15]**.
- Even if a quarantine attribute were ever present (for example, if applying an update from a user-downloaded file), passing `--noqtn` to `ditto` or calling `removexattr(..., "com.apple.quarantine", XATTR_NOFOLLOW)` (as Sparkle does in `SUFileManager.m:98-157`) prevents App Translocation on relaunch. Because Shaman's release bundles are Developer ID-signed, hardened-runtime, notarized, and stapled, Gatekeeper and XProtect still validate the signature cleanly.

### 4. macOS 13+ App Management TCC protection (`NSUpdateSecurityPolicy`)

A major macOS-specific pitfall introduced in macOS 13 Ventura (WWDC 2022 Session 10096, [*What's new in privacy*](https://developer.apple.com/videos/play/wwdc2022/10096/)):

- macOS protects installed `.app` bundles from modification by other apps via the **App Management** privacy permission (`NSAppBundlesUsageDescription`).
- Per Apple's [`NSUpdateSecurityPolicy`](https://developer.apple.com/documentation/bundleresources/information-property-list/nsupdatesecuritypolicy) documentation, signed apps allow processes signed by the **same Team ID** to modify their bundle by default without triggering an App Management prompt.
- **Critical implication for Shaman (#953 / #954)**:
  - `Shaman.app` (`ai.shaman.desktop`) and `Contents/Helpers/shaman` (`ai.shaman.cli`) share Shaman's Developer ID Team ID. When `Shaman.app` itself—or a detached `shaman` Server/helper launched by `Shaman.app` or `launchd`—replaces `/Applications/Shaman.app`, the responsible process has Shaman's Team ID and **does not trigger an App Management prompt**.
  - **Pitfall**: When a user runs `shaman update` directly in Terminal.app, iTerm2, Ghostty, or VS Code's terminal, macOS TCC attributes filesystem writes to the terminal emulator as the *responsible process* (a different Team ID!). Modifying `/Applications/Shaman.app` directly from that shell child process can trigger an unexpected *"Terminal would like to update or delete applications"* TCC prompt or fail with `EPERM` if denied **[inferred from macOS TCC responsible-process attribution; should be verified on macOS 15]**.
  - **Mitigation**: Have the **Server** (when running detached under `Shaman.app` or `launchd`) or `Shaman.app` own the bundle swap, rather than having a foreground TUI/CLI child of Terminal.app mutate `Shaman.app` directly. If a user runs `shaman update` with no Server running from a terminal and encounters `EPERM` on `/Applications/Shaman.app`, surface a clear message explaining the macOS App Management permission or suggesting updating from the Shaman app / re-running `install.sh`.
- **Standard (non-admin) users and `/Applications`**: `/Applications` is owned `root:admin` (`0775`). A standard (non-admin) macOS user cannot write to `/Applications` without elevation, whereas `~/Applications` is user-writable. Probe writability of the bundle's parent directory upfront (never prompt for admin credentials).

### 5. Launch Services and Dock icon refresh

- After atomically swapping `Shaman.app`, Finder, Launch Services, and the Dock can briefly cache stale version metadata or an old App icon.
- Per Apple's Launch Services Concepts and Sparkle's battle-tested implementation ([`SUFileManager.m:591-620`](https://github.com/sparkle-project/Sparkle/blob/2.x/Sparkle/SUFileManager.m)), calling `futimes(fd, NULL)` (equivalent to `/usr/bin/touch`, opened with `O_RDONLY | O_SYMLINK` so symlinks are not followed) on the swapped `Shaman.app` directory updates its modification timestamp and notifies Launch Services/Finder to re-read `Info.plist`, `Assets.car`, and `AppIcon.icns`. Sparkle explicitly notes that `LSRegisterURL()` alone proved unreliable in practice compared to updating mtime.
- Running `/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f <bundle_path>` can be used as an optional best-effort belt-and-braces step, but `futimes` on `Shaman.app` is the primary mechanism (and requires no private binary path).

### 6. `LaunchAgent` Keeper interaction

- Shaman's macOS Login start writes `~/Library/LaunchAgents/ai.shaman.server.<channel>.plist` (`src/login_start/launchd.rs:56-85`) with `RunAtLoad = true`, `AbandonProcessGroup = true`, no `KeepAlive`, and `ProgramArguments[0]` pointing at the registered stable path (`/Applications/Shaman.app/Contents/Helpers/shaman` or `~/.local/bin/shaman`).
- Because the swap replaces `Shaman.app` atomically without changing its path:
  - The running Keeper (`shaman __keep-server`) continues executing cleanly from the unlinked old Mach-O vnode (no code-signature crash because the old binary was not overwritten in place).
  - During update, the Server is stopped as a **Replacement** (not a Manual stop) and the new Server immediately takes the Channel election lock. Because the Keeper requires two consecutive free looks (10 seconds, `crates/shaman-managed-client/src/keeper.rs:50-55`) before launching a replacement, a prompt Server swap completes without Keeper interference.
  - On any future Server crash or at the next login, the Keeper execs the path in `ProgramArguments[0]`, automatically running the new `shaman`. No `launchctl` command or plist rewrite is needed (preserving ADR-0063's rule of never running `launchctl bootstrap`/`bootout`).

### 7. Cleanly quitting and relaunching `Shaman.app`

- macOS enforces single-instance for `.app` bundles via Launch Services (`crates/shaman-desktop/src/os.rs:903`). If you invoke `open /Applications/Shaman.app` while the old `Shaman.app` is still exiting, Launch Services simply activates the dying old process instead of launching the new bundle.
- **Clean relaunch sequence**:
  1. Stage and verify the new `Shaman.app` (and swap it atomically — or hand off to a detached helper process / the new `Contents/Helpers/shaman __finish-update` running outside the dying app's process group).
  2. Quit the old `Shaman.app` cleanly (via its own `Quit` service on the UI thread, not `SIGKILL`, so Rune tears down windows cleanly).
  3. The detached helper polls until the old `shaman-desktop` PID has exited (`kill(pid, 0) == ESRCH` or `kqueue` `EVFILT_PROC` `NOTE_EXIT`), with a bounded timeout.
  4. The helper launches the updated bundle via `/usr/bin/open <bundle_path>` (or `/usr/bin/open -n <bundle_path>` if needed; once the old PID has exited, plain `open <bundle_path>` launches the new bundle via Launch Services as a normal GUI app, inheriting no terminal environment and activating the window). Per Apple's [`NSWorkspace.openApplication(at:configuration:)`](https://developer.apple.com/documentation/appkit/nsworkspace/3172700-openapplication) and `open(1)` documentation, launching through Launch Services ensures proper Dock tile association, notification permissions (`UNUserNotificationCenter`), and bundle identity.

---

## Windows mechanics and pitfalls

### 1. Replacing locked running executables without elevation

On Windows, a running `.exe` is backed by an active kernel image section (`SEC_IMAGE`): attempting to open it for write, overwrite it (`CopyFileW` / `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` targeting it), or delete it (`DeleteFileW`) fails with `ERROR_ACCESS_DENIED` (5) or `ERROR_SHARING_VIOLATION` (32) ([Microsoft Learn: `MoveFileExW`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw), [`ReplaceFileW`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew)).

**Crucial NTFS fact**: Windows **does** allow **renaming** a running `.exe` within the same volume (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, i.e., `std::fs::rename`), because renaming modifies only the parent directory entry and does not alter or delete the active image section. Once renamed (e.g., `shaman.exe` -> `.shaman.exe.old.<id>`), the original filename is immediately free and the new `shaman.exe` can be moved into place atomically.

#### Comparison of Windows replacement techniques (all unelevated)

| Technique | How it works | Works with multiple running `shaman.exe` (Server + Keeper + open TUIs)? | Elevation needed? | Defender / EDR risk | Fit for Shaman |
| --- | --- | --- | --- | --- | --- |
| **1. Rename-aside + opportunistic startup cleanup** | Rename `shaman.exe` -> `.shaman.exe.old.<id>` and `shaman-desktop.exe` -> `.shaman-desktop.exe.old.<id>` in `%LOCALAPPDATA%\Programs\shaman`; move staged new `shaman.exe`, `shaman-desktop.exe`, and `app-icon-256.png` into place. On every startup, try deleting any `.old.*` files (ignoring sharing errors for still-running old TUIs/Keepers). | **Yes** — open TUIs and the Keeper keep running on the renamed file without being killed. | **No** | **Lowest** (normal `MoveFileExW` + `DeleteFileW`, no self-copying or `cmd.exe`). | **Best base primitive** (pair with #2 for desktop relaunch + Server swap). |
| **2. Detached helper / trampoline executable** | Spawn the *staged new* `shaman.exe` (or a copy in `%LOCALAPPDATA%\shaman\update-staging\`) with `CREATE_NO_WINDOW` and `--wait-pid <desktop_pid>`. Helper waits for old `shaman-desktop.exe` to exit, stops/replaces Server, performs rename-aside swap of both binaries, verifies new Server `/health`, relaunches new `shaman-desktop.exe`, and deletes `.old` files if unlocked (leaving any TUI-locked `.old` for startup sweep). | **Yes** (when combined with rename-aside for `shaman.exe`). | **No** | **Low** (no `.CRT$XCV`, no `cmd.exe`, signed once Windows signing is added). | **Recommended orchestration** on top of #1. |
| **3. `self-replace` crate** ([`src/windows.rs`](https://github.com/mitsuhiko/self-replace/blob/main/src/windows.rs)) | Renames `current_exe()`, copies it to `.__selfdelete__.exe` with `FILE_FLAG_DELETE_ON_CLOSE`, runs pre-`main` `.CRT$XCV` hook, waits on parent handle, deletes relocated exe, spawns `cmd.exe /c exit` to close handle. | **No** — only replaces `current_exe()`, fails to delete `old_exe` if another `shaman.exe` (Keeper/TUI) holds it, `MAX_PATH` limit, UB pre-`main` hook. | No | **High** (self-replicating temp `.exe` + `cmd.exe` trigger AV/EDR heuristics). | **Reject**. |
| **4. `MoveFileExW(..., MOVEFILE_DELAY_UNTIL_REBOOT)`** | Registers deletion/rename in `HKLM\...\PendingFileRenameOperations`. | N/A | **Yes** — [Microsoft Learn](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw) explicitly states this requires Administrators group or `LocalSystem`. | Low | **Unusable** (violates no-elevation constraint and requires reboot). |
| **5. `SetFileInformationByHandle` (`FILE_DISPOSITION_POSIX_SEMANTICS`)** | Marks file for immediate unlink from namespace when delete handle closes ([MS-FSCC `FileDispositionInformationEx`](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/52df7798-8330-474b-ac31-9afe8075640c)). | **No** — active `SEC_IMAGE` mappings still block deletion with `STATUS_CANNOT_DELETE` unless `FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK` is bypassed (which Windows restricts/rejects on active image sections in standard NTFS user-mode calls) and fails on non-NTFS volumes. | No | Medium (widely associated with malware self-delete PoCs). | **Reject**. |

**Antivirus / Defender transient lock retry**: Immediately after extracting or moving a new `.exe` on Windows, Microsoft Defender's real-time minifilter (`MsMpEng.exe`) briefly opens the file for scanning, causing transient `ERROR_SHARING_VIOLATION` (32) or `ERROR_ACCESS_DENIED` (5) on the very next `rename` or `CreateProcessW` call. Retry file renames and initial spawn with short backoff (e.g., 50 ms -> 300 ms, up to ~3–5 s, mirroring `Copy-FileWithRetry` in `scripts/install.ps1:202-214`).

### 2. Coordinating Server, Scheduled Task Keeper, open TUIs, and Start Menu shortcut

- **Open TUIs (`shaman.exe`)**: Unlike `scripts/install.ps1:252-257` (which had to kill every `shaman.exe` process because `Copy-Item -Force` overwrites in place), rename-aside allows swapping `shaman.exe` **without killing open TUIs**. Each open TUI keeps executing from `.shaman.exe.old.<id>`; when the Server is replaced by the new `shaman.exe`, the TUI's reconnect recovery detects the protocol/release change and displays ADR-0083's "restart to use the updated version" message. Once the user closes the old TUI, the next Shaman launch deletes the unlocked `.shaman.exe.old.<id>`.
- **Scheduled Task Keeper (`shaman.exe __keep-server`)**: Registered via `schtasks /Create /XML` with `InteractiveToken` and `LeastPrivilege` (`src/login_start/task_scheduler.rs:91-120`), pointing at `%LOCALAPPDATA%\Programs\shaman\shaman.exe`. With rename-aside, the running Keeper continues safely on `.shaman.exe.old.<id>`, ignores the intentional Server replacement, and any subsequent crash restart or next logon executes the new `%LOCALAPPDATA%\Programs\shaman\shaman.exe`. No `schtasks` re-registration is needed.
- **Desktop app (`shaman-desktop.exe`) and single-instance pipe**: `shaman-desktop.exe` claims a per-user named pipe via `rune::single_instance(id)` (`crates/shaman-desktop/src/os.rs:902`). The old `shaman-desktop.exe` **must exit** (and the helper must wait on its process handle via `WaitForSingleObject` until signaled) before launching the new `shaman-desktop.exe`; otherwise the new window immediately exits with `Launch::Leave`.
- **Start Menu shortcut (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Shaman.lnk`)**: `scripts/install.ps1:268-286` creates `Shaman.lnk` targeting `%LOCALAPPDATA%\Programs\shaman\shaman-desktop.exe` with `IconLocation = "<resolvedDesktop>,0"`, and `shaman-desktop.exe` registers its own `HKCU\Software\Classes\AppUserModelId\ai.shaman.desktop` on startup (`crates/shaman-desktop/src/os.rs:1095`). Because the executable path does not change across updates, `Shaman.lnk` stays valid and does **not** need COM/PowerShell recreation on routine updates (only refresh `app-icon-256.png` beside `shaman-desktop.exe` via rename-aside).

### 3. Relaunching `shaman-desktop.exe` without a console window flash

- Release builds of `shaman-desktop.exe` use `#![windows_subsystem = "windows"]` (ADR-0083), so launching `shaman-desktop.exe` directly never allocates a console window.
- **Where a console flash happens**: `shaman.exe` is a **console-subsystem** executable (required so the TUI owns its terminal). If `shaman-desktop.exe` spawns `shaman.exe` as an update helper without the right creation flag, Windows allocates a visible console window that flashes on screen!
- Per Microsoft Learn's [*Process Creation Flags*](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags):
  - Pass **`CREATE_NO_WINDOW` (`0x0800_0000`)** when spawning any console-subsystem helper (`shaman.exe`), with stdin/stdout/stderr set to `Stdio::null()` (or redirected to a log file).
  - **Do NOT combine `CREATE_NO_WINDOW` with `DETACHED_PROCESS` (`0x0000_0008`)**: Microsoft's docs explicitly state that `CREATE_NO_WINDOW` is **ignored** when combined with `DETACHED_PROCESS` or `CREATE_NEW_CONSOLE`. (`CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW` is valid and detaches `Ctrl+C` delivery without a console flash.)
  - When the helper launches the updated `shaman-desktop.exe`, pass `CREATE_NEW_PROCESS_GROUP` (and `CREATE_BREAKAWAY_FROM_JOB` only if needed, with fallback to without it if the current Job Object lacks `JOB_OBJECT_LIMIT_BREAKAWAY_OK`, which would otherwise fail `CreateProcessW` with `ERROR_ACCESS_DENIED`). Because `shaman-desktop.exe` is a GUI-subsystem binary, it opens cleanly with zero console flash.

### 4. Defender, SmartScreen, and Smart App Control for unsigned executables

Building on the Windows signing findings in `0771`:

- **SmartScreen and Mark of the Web (`Zone.Identifier`)**: Microsoft Defender SmartScreen's "Windows protected your PC" download prompt keys on the `Zone.Identifier` NTFS Alternate Data Stream (`ZoneId=3`, [Microsoft Learn: `Unblock-File`](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.utility/unblock-file)). Files downloaded over HTTPS by `reqwest` and written through `std::fs::File` do **not** get a `Zone.Identifier` ADS, so in-app updates do not trigger the interactive SmartScreen download prompt **[inferred from Microsoft's `Zone.Identifier` and SmartScreen documentation; verify on Windows 11]**.
- **Smart App Control (SAC)**: Unlike SmartScreen, Windows 11's [Smart App Control](https://learn.microsoft.com/en-us/windows/apps/develop/smart-app-control/overview) enforces kernel-level code integrity *regardless of Mark of the Web*. In Enforcement mode, SAC blocks any unsigned binary that lacks positive cloud reputation—with no "Run anyway" button—meaning **unsigned in-app updates will fail to execute on SAC-enforced Windows 11 machines** until Shaman signs Windows release binaries (e.g., via Azure Artifact Signing, ~$9.99/month as researched in `0771`).
- **Windows Defender real-time AV**: Newly built unsigned Rust binaries—especially ones using self-copying/self-deleting tricks or invoking `cmd.exe`/`powershell.exe`—occasionally trigger Defender heuristic false positives (`Win32/Wacapew` etc.). Keeping the updater purely native Rust (`MoveFileExW` + `CreateProcessW`, no `cmd.exe`, no PowerShell, no `.CRT$XCV`) minimizes false-positive surface while unsigned, and Authenticode signing eliminates both SAC blocks and most Defender friction.

---

## Linux mechanics and pitfalls

### 1. Atomic replacement of `shaman`, `shaman-desktop`, `.desktop`, and icons

- On Linux, attempting to open a currently executing ELF binary for writing (`O_WRONLY` / `O_TRUNC`) fails with `ETXTBSY` ([`open(2)`](https://man7.org/linux/man-pages/man2/open.2.html)).
- Conversely, [`rename(2)`](https://man7.org/linux/man-pages/man2/rename.2.html) on the **same filesystem** atomically replaces the target directory entry while running processes (`shaman` Server, Keeper, open TUIs, `shaman-desktop`) continue executing undisturbed from the unlinked old inode until they exit.
- **Important**: Never stage in `/tmp` and call `rename()` into `~/.local/bin`—`/tmp` is frequently a separate `tmpfs` mount, causing `EXDEV` (`Invalid cross-device link`). Always stage hidden sibling files inside each target directory:
  - Binaries (mode `0755`): `~/.local/bin/.shaman.new.<id>` and `~/.local/bin/.shaman-desktop.new.<id>` (or whatever directory `current_exe()` resolves to).
  - Desktop entry (mode `0644`): `$XDG_DATA_HOME/applications/.ai.shaman.desktop.desktop.new.<id>` with `Exec=` formatted to the absolute path of `shaman-desktop` (mirroring `format_desktop_exec` in `scripts/install.sh:233-280`, because the desktop launcher's `$PATH` may omit `~/.local/bin` as noted in `0771`).
  - Hicolor icons (mode `0644`): `$XDG_DATA_HOME/icons/hicolor/{scalable/apps/ai.shaman.desktop.svg,48x48/apps/ai.shaman.desktop.png,256x256/apps/ai.shaman.desktop.png}` staged as sibling temp files and renamed into place.
- **Lockstep multi-file swap**: Before replacing `shaman` and `shaman-desktop`, create hard-link or rename-aside backups (`.shaman.prev.<id>`, `.shaman-desktop.prev.<id>`) in the same directory (or use [`renameat2(2)`](https://man7.org/linux/man-pages/man2/rename.2.html) with `RENAME_EXCHANGE` on Linux 3.15+ with fallback to `link`/`rename` on filesystems that return `EINVAL`/`ENOSYS`). If swapping `shaman-desktop` fails after `shaman` succeeds, immediately restore `.shaman.prev.<id>` so the two binaries never drift across `PROTOCOL_VERSION` boundaries (ADR-0083).
- **Desktop cache refreshes**: Best-effort invoke `update-desktop-database "$XDG_DATA_HOME/applications"` and (when `$XDG_DATA_HOME/icons/hicolor/index.theme` exists) `gtk-update-icon-cache -q -t "$XDG_DATA_HOME/icons/hicolor"`, ignoring missing binaries or non-zero exits (matching `scripts/install.sh:600-606`).
- **Desktop relaunch**: Wait for the old `shaman-desktop` PID to exit and release its Rune per-user single-instance Unix socket (`crates/shaman-desktop/src/os.rs:902`) before spawning the new `shaman-desktop` detached (`setsid()`).

### 2. `systemd --user` Keeper interaction

- Shaman's Linux Login start registers `~/.config/systemd/user/shaman-server-<channel>.service` (`src/login_start/systemd.rs:76-93`) with `Type=simple`, `Restart=no`, `KillMode=process` ([`systemd.kill(5)`](https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html)), and `ExecStart="<path>/shaman" __keep-server ...`.
- Replacing `<path>/shaman` via atomic `rename(2)` leaves the running Keeper untouched on its old unlinked inode. Because the Keeper only monitors the election lock and last-stop record and does not re-check builds after startup, an update that stops the old Server as a Replacement and starts the new Server transitions smoothly without tripping the Keeper. On any future Server crash or at the next login, `spawn_detached` / `systemd` executes the new binary at `<path>/shaman`. No `systemctl --user daemon-reload` or unit restart is required when the installed path is unchanged.

### 3. Detecting non-writable or externally managed install paths

Linux (and macOS) users frequently install binaries via distro packages, Homebrew, Nix, Snap, Flatpak, or `cargo install`, or run directly from a build tree. Attempting an in-place self-update on any of these will either fail with `EACCES`/`EROFS` or corrupt a package manager's database.

Detect **before downloading** (combining filesystem truth with path heuristics, extending `src/login_start/lasting.rs` and `crates/shaman-desktop/src/lasting.rs`):

1. **Authoritative writability probe (all platforms)**:
   - Resolve `std::env::current_exe()` (following symlinks with `fs::canonicalize`, and on macOS resolving to the enclosing `Shaman.app` bundle directory).
   - On Unix, check `statvfs(parent)` for `ST_RDONLY` (read-only mount, e.g., `/nix/store`, `/usr` on immutable distros like Fedora Silverblue/Bazzite, Snap squashfs, macOS mounted `.dmg`).
   - Perform an actual probe: create and immediately remove a temporary file in the target parent directory (`tempfile::NamedTempFile::new_in(parent)`). This is strictly more accurate than `access(W_OK)` because it accounts for ACLs, read-only bind mounts, immutable attributes, SELinux/AppArmor, and Windows directory ACLs in one portable call.
2. **Externally managed & non-lasting path heuristics** (checked against *both* raw and canonicalized paths, since Homebrew and Nix use symlinks):
   - **Temporary / ephemeral / build paths**: reuse `shaman_managed_client::temporary` and `crates/shaman-desktop/src/lasting.rs` (`DiskImage`, AppTranslocation, `/tmp`, `%TEMP%`), plus Cargo build directories (`target/debug`, `target/release`, `CACHEDIR.TAG` from `src/login_start/lasting.rs:46-51`).
   - **Package managers**:
     - System/distro paths: `/usr/bin`, `/usr/sbin`, `/bin`, `/sbin`, `/usr/lib`, `/usr/libexec`, `/opt/` (except user-writable custom locations if explicitly opted in — safest default is to treat `/usr` and `/bin` as externally managed).
     - Homebrew: path components `Cellar`, `Caskroom`, or prefixes `/opt/homebrew`, `/home/linuxbrew/.linuxbrew`.
     - Nix: `/nix/store`, `/run/current-system`, `.nix-profile`.
     - Snap / Flatpak: `/snap/`, `/app/`, `/var/lib/flatpak`, `~/.local/share/flatpak` (and env vars `SNAP`, `FLATPAK_ID`).
     - Windows package managers (if ever distributed via them): `winget` / `Program Files` / `scoop` (`\scoop\apps\`).
     - Cargo install (`~/.cargo/bin`): writable by the user, so a write-probe passes; decide in #953/#954 whether `~/.cargo/bin` should be treated as externally managed (prompting `cargo install`) or self-updatable.
   - **Behavior when externally managed or non-writable**: Never prompt for elevation. Mark the install as externally managed / read-only in update status so Clients can still *notify* the user that a newer version exists while explaining why in-app apply is disabled (e.g., *"Installed in a read-only or package-managed location — update via your package manager"*).

---

## Rollback and failure recovery

A production self-updater faces **two distinct failure windows**, and each requires a different safeguard.

### Window 1: Pre-commit and mid-swap failures (zero user impact)

1. **Full staging before mutation**: Download to a private staging dir, verify Ed25519 signature + SHA-256 digest (#952), extract into a staging dir **on the same filesystem** as the install target, and verify layout (`shaman` present; for desktop installs, `shaman-desktop` + resources/icons present; on macOS, `codesign --verify --deep --strict` and `ai.shaman.cli` identifier check).
2. **Pre-swap smoke check**: Before touching any live file, execute the staged `shaman --version` (under a short timeout, e.g., 5 s) and verify its exit code and version match the target release, and read its `build_identity` (`crates/shaman-managed-client/src/build_identity.rs`). This immediately catches:
   - Linux shared-library / glibc mismatches (e.g., `GLIBC_2.39 not found` or missing `libxkbcommon`),
   - Wrong CPU architecture or corrupted binary,
   - Windows Smart App Control execution blocks (`ERROR_ACCESS_DENIED` / `ERROR_APP_INIT_FAILURE` on spawn) **before** replacing the working binary!
3. **Reversible swap**: Move/swap existing binaries/bundle into sibling `.prev.<id>` names (never delete them yet), then move staged files into live paths. If any file in a multi-file swap fails (e.g., `shaman-desktop` fails after `shaman` moved), immediately reverse the completed renames so the install stays at 100% previous version.

### Window 2: Post-swap broken launch (crash recovery & automatic rollback)

Even a signed binary that passes `--version` can crash on real startup (e.g., a panic in Server startup, a broken SQLite migration, or a Rune/wgpu initialization panic in `shaman-desktop`).

Proven recovery architecture (combining the health-gate pattern of Chromium/Omaha with A/B backup slots and a trial sentinel):

1. **Pre-update SQLite snapshot (critical for real rollback)**:
   - Shaman runs `diesel_migrations` automatically on Server startup (`Cargo.toml:105`). If version `N+1` applies a forward-only schema migration and then crashes, rolling back the binary to version `N` alone could fail to open the migrated database!
   - **Mitigation**: Before stopping the old Server (or immediately after stopping it cleanly so SQLite WAL is checkpointed/quiesced), copy the Channel's SQLite database file(s) to a pre-update backup (e.g., `shaman.db.pre-update.<from_version>`). If rollback triggers before the new Server commits healthy, restore both the `.prev` binaries **and** the pre-update DB snapshot. Delete the DB snapshot once the new version passes its stability gate.
2. **Synchronous Server health gate (highest-value automatic rollback)**:
   - Because the update helper is already running outside the Server process, it swaps the binaries, starts the new `shaman __server`, and probes `/health` (reusing `shaman_managed_client::lifecycle::probe`) until the new Server answers healthy with the expected new `build_identity` (within `startup_timeout`, e.g., 10–15 s).
   - **If the new Server exits early or fails to reach `/health`**:
     1. Stop the failing new Server process if still alive.
     2. Swap the `.prev` backup binaries/bundle back into place (via `RENAME_SWAP` on macOS or rename-aside on Windows/Linux).
     3. Restore the pre-update SQLite snapshot if one was taken.
     4. Restart the old Server so attached Clients reconnect seamlessly.
     5. Record `failed_version` (e.g., in a small `update-state.json` in the Channel's state dir) so background auto-update skips retrying that exact version until a *newer* release appears, preventing crash-loops.
3. **Desktop app trial sentinel**:
   - Before launching the upgraded `shaman-desktop`, the helper writes a small sentinel file in the Channel's state dir (`pending-update.json`: `{ from_version, to_version, backup_paths, db_backup_path, desktop_attempts }`).
   - Once the upgraded `shaman-desktop` completes initialization (opens its window / renders first frame and attaches to the new Server), it clears `pending-update.json` and deletes the `.prev` backups and pre-update DB snapshot.
   - If the newly launched `shaman-desktop` exits non-zero or crashes within a short grace window (e.g., first 5 seconds while the helper is still supervising, or detected by `shaman` / `shaman-desktop` on the next launch if `pending-update.json` still exists with `attempts >= 2`), roll back to `.prev` (and DB snapshot if no new user turns were written) and record `failed_version`.
4. **Opportunistic cleanup of leftover `.old` / `.prev` artifacts**:
   - On Windows, `.shaman.exe.old.<id>` may remain locked by an open TUI long after the update commits. Store a clean prefix (e.g., `.shaman.old.` / `.shaman-desktop.old.`) in the install directory (or sibling hidden subdir) and sweep unlocked files matching that prefix on every `shaman` / `shaman-desktop` startup.

---

## Summary of recommendations for downstream decision tickets

- **For #952 (manifest, Ed25519 signing, CI release pipeline)**:
  - Add a macOS companion archive (`shaman-desktop-<tag>-aarch64-apple-darwin.zip` created with `ditto -c -k --keepParent` from the *already-stapled* `Shaman.app`) alongside the human `.dmg`, so the macOS in-app updater never has to mount disk images with `hdiutil`.
- **For #953 (update ownership, Server/Client coordination, Settings)**:
  - Do not pull in `self_update`, `axoupdater`, `self-replace`, Sparkle, or Velopack; build a lean custom Rust updater inside Shaman's workspace.
  - On macOS, ensure the swap of `Shaman.app` is owned/executed by a process with Shaman's Developer ID Team ID (`Shaman.app` or a detached `shaman` Server/helper), **not** directly by a foreground `shaman` child of a third-party terminal emulator, to avoid macOS 13+ App Management TCC prompts.
  - Detect read-only and externally managed installs upfront and fall back to notify-only mode rather than attempting elevation.
- **For #954 (apply, restart, Keeper, rollback mechanics)**:
  - **macOS**: `ditto -x -k --noqtn` into sibling staging dir -> `codesign --verify --deep --strict` + `shaman --version` smoke check -> `renamex_np(RENAME_SWAP)` -> `futimes` on `Shaman.app` -> Server replacement + `/health` gate -> quit old `Shaman.app`, wait for PID exit -> `/usr/bin/open <bundle_path>`.
  - **Windows**: pure-Rust `zip` extraction into staging dir -> `shaman.exe --version` smoke check (catches SAC blocks before swap!) -> spawn staged helper with `CREATE_NO_WINDOW` (without `DETACHED_PROCESS`) -> wait for old `shaman-desktop.exe` exit (releasing Rune's named pipe) -> rename-aside `shaman.exe` and `shaman-desktop.exe` (leaving open TUIs and Scheduled Task Keeper intact) -> move new binaries + `app-icon-256.png` into place (with Defender-scan retry backoff) -> Server replacement + `/health` gate -> relaunch `shaman-desktop.exe` -> sweep unlocked `.old` files on future startups.
  - **Linux**: pure-Rust `tar`+`flate2` extraction into sibling staging files on the same filesystem -> `shaman --version` smoke check -> backup `.prev` + atomic `rename(2)` of `shaman`, `shaman-desktop`, `.desktop` (absolute `Exec=`), and hicolor icons -> best-effort `update-desktop-database` / `gtk-update-icon-cache` -> Server replacement + `/health` gate -> wait for old `shaman-desktop` exit (releasing Rune's Unix socket) -> detached `setsid` relaunch.
  - **Rollback**: Pre-update SQLite snapshot + synchronous Server `/health` gate with automatic `.prev` restore + `failed_version` suppression + desktop startup sentinel.

---

## Not determined (verify on real hardware during validation)

- Whether macOS 15 Sequoia triggers an **App Management** TCC prompt when a detached `shaman` Server (originally spawned by a TUI inside Terminal.app) modifies `/Applications/Shaman.app`, vs one spawned by `Shaman.app` or `launchd` (responsible-process inheritance across `setsid()`).
- Whether `reqwest`-downloaded archives on macOS 15 ever inherit `com.apple.quarantine` when `Shaman.app` itself was originally downloaded via a browser, or stay quarantine-free as expected when `LSFileQuarantineEnabled` is absent.
- Exact Windows 11 Smart App Control error code when `Command::new(staged_shaman).arg("--version")` is blocked in Enforcement mode, and how reliably the pre-swap smoke check catches it cleanly before mutating the install.
- Whether `shaman.exe` launched via `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` from a GUI `shaman-desktop.exe` produces zero console flicker on both Windows 10 and Windows 11 (including Windows Terminal as default console host).

---

## Primary sources

### Apple
- [Updating Mac Software](https://developer.apple.com/documentation/security/updating_mac_software) — kernel code-signature page caching and why signed binaries must be atomically replaced rather than overwritten in place.
- [`NSUpdateSecurityPolicy`](https://developer.apple.com/documentation/bundleresources/information-property-list/nsupdatesecuritypolicy) — macOS 13+ bundle modification rules and same-Team-ID default allowance.
- [WWDC 2022 Session 10096: What's new in privacy](https://developer.apple.com/videos/play/wwdc2022/10096/) — App Management privacy protection for app bundles.
- [Customizing the notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) — stapling `.app` bundles before zipping (`.zip` cannot be stapled directly).
- [Gatekeeper and runtime protection](https://support.apple.com/guide/security/gatekeeper-and-runtime-protection-sec5599b66df/web) — `com.apple.quarantine`, notarization, and App Translocation.
- [`FileManager.replaceItemAt(_:withItemAt:backupItemName:options:)`](https://developer.apple.com/documentation/foundation/filemanager/1407827-replaceitemat) and [`NSWorkspace.openApplication(at:configuration:)`](https://developer.apple.com/documentation/appkit/nsworkspace/3172700-openapplication).
- [`ditto(1)` manual page](https://keith.github.io/xcode-man-pages/ditto.1.html) — symlink, `--rsrc`, `--extattr`, and `--noqtn` behavior.

### Microsoft
- [`MoveFileExW`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw) — `MOVEFILE_REPLACE_EXISTING` and Administrator/`LocalSystem` requirement for `MOVEFILE_DELAY_UNTIL_REBOOT`.
- [`ReplaceFileW`](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-replacefilew) — atomic file replacement semantics and handle restrictions.
- [MS-FSCC: `FileDispositionInformationEx`](https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/52df7798-8330-474b-ac31-9afe8075640c) — `FILE_DISPOSITION_POSIX_SEMANTICS` and `FILE_DISPOSITION_FORCE_IMAGE_SECTION_CHECK`.
- [Process Creation Flags](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags) — `CREATE_NO_WINDOW`, `DETACHED_PROCESS`, `CREATE_NEW_PROCESS_GROUP`, and `CREATE_BREAKAWAY_FROM_JOB` interactions.
- [Smart App Control overview](https://learn.microsoft.com/en-us/windows/apps/develop/smart-app-control/overview) — enforcement-mode blocking of unsigned binaries regardless of Mark of the Web.
- [`Unblock-File`](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.utility/unblock-file) — `Zone.Identifier` alternate data stream (`ZoneId=3`).

### Linux / freedesktop.org / systemd
- [`rename(2)` / `renameat2(2)`](https://man7.org/linux/man-pages/man2/rename.2.html) — POSIX atomic replacement on the same filesystem, `EXDEV`, and `RENAME_EXCHANGE`.
- [`open(2)`](https://man7.org/linux/man-pages/man2/open.2.html) — `ETXTBSY` when opening an executing image for write.
- [`systemd.kill(5)`](https://www.freedesktop.org/software/systemd/man/latest/systemd.kill.html) — `KillMode=process` semantics.
- [Desktop Entry Specification 1.5](https://specifications.freedesktop.org/desktop-entry/latest/) and [Icon Theme Specification 0.13](https://specifications.freedesktop.org/icon-theme/latest/).

### Updater libraries and reference implementations (source code read directly)
- `jaemk/self_update` v1.3.4: [`Cargo.toml`](https://github.com/jaemk/self_update/blob/master/Cargo.toml), [`src/update.rs`](https://github.com/jaemk/self_update/blob/master/src/update.rs) (lines 816–827, 1540–1700, 1862–1955).
- `axodotdev/axoupdater`: [`axoupdater/Cargo.toml`](https://github.com/axodotdev/axoupdater/blob/main/axoupdater/Cargo.toml), [`axoupdater/src/lib.rs`](https://github.com/axodotdev/axoupdater/blob/main/axoupdater/src/lib.rs).
- `mitsuhiko/self-replace`: [`src/windows.rs`](https://github.com/mitsuhiko/self-replace/blob/main/src/windows.rs) (full file).
- `sparkle-project/Sparkle` `2.x`: [Sandboxing docs](https://sparkle-project.org/documentation/sandboxing/), [`Sparkle/SUFileManager.m`](https://github.com/sparkle-project/Sparkle/blob/2.x/Sparkle/SUFileManager.m) (lines 22, 98–157, 360, 591–625).
- `velopack/velopack`: [Velopack docs](https://docs.velopack.io/), [`src/lib-rust/Cargo.toml`](https://github.com/velopack/velopack/blob/develop/src/lib-rust/Cargo.toml).
- Tauri v2: [Updater Plugin docs](https://v2.tauri.app/plugin/updater/).
- `zed-industries/zed`: [`crates/auto_update/src/auto_update.rs`](https://github.com/zed-industries/zed/blob/main/crates/auto_update/src/auto_update.rs) (lines 52–98, 904–916, 1196–1356).

### Shaman repository (`main` at `7cf9ecac`)
- `CONTEXT.md` (Server, Manual stop, Restart, Login start, Keeper, Client, TUI, Desktop app, Channel)
- `Cargo.toml` and `crates/shaman-desktop/Cargo.toml`
- `docs/adr/0050-keep-the-server-identity-key-in-the-platform-credential-store.md`
- `docs/adr/0063-start-a-server-at-login-through-a-keeper-rather-than-a-service-managers-restarts.md`
- `docs/adr/0083-ship-the-desktop-app-as-a-second-executable-that-carries-and-launches-shaman.md`
- `scripts/install.sh`, `scripts/install.ps1`, `scripts/package-desktop.sh`
- `src/provider/acp_registry/unpack.rs`
- `src/login_start.rs`, `src/login_start/{lasting,launchd,systemd,task_scheduler}.rs`
- `crates/shaman-managed-client/src/{build_identity,keeper,launcher,lifecycle}.rs`
- `crates/shaman-desktop/src/{carried,lasting,launch,os,restart}.rs`
- `docs/research/0771-shipping-a-windowed-app-from-github-releases.md` (on branch `research/shipping-a-windowed-app`)
