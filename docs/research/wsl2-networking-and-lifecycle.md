# WSL2 Networking, Process Lifecycle, and `wsl.exe` Mechanics

> Research notes for [jake-tucker/shaman#1024](https://github.com/jake-tucker/shaman/issues/1024) (parent map: [#1023](https://github.com/jake-tucker/shaman/issues/1023)).
>
> **Primary sources audited:**
> - [`microsoft/WSL`](https://github.com/microsoft/WSL/tree/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3) C++ source at commit `b2145a3f8a0472632fe75cec28bd3109cb6ee9c3` (referenced below as `WSL:<path>#L<lines>`)
> - [`MicrosoftDocs/WSL`](https://github.com/MicrosoftDocs/WSL/tree/526e57752f7241dc7e98f14b1033905e8e675587) official Microsoft Learn documentation at commit `526e57752f7241dc7e98f14b1033905e8e675587` (referenced below as `Docs:<file>#L<lines>`)
> - Microsoft Win32 / Hyper-V documentation (`learn.microsoft.com`) and official `microsoft/WSL` release notes & issues.

---

## Executive Summary

1. **`wsl.exe` discovery & execution**: `wsl.exe --list --verbose` emits **non-localized** English headers (`NAME`, `STATE`, `VERSION`) and 7 hardcoded English states (`Running`, `Stopped`, `Installing`, `Uninstalling`, `Converting`, `Exporting`, `Compacting`), whereas `--list` without `--verbose` is localized and hides transitional states. `wsl.exe` writes **UTF-16LE** by default unless `WSL_UTF8=1` (exact string `"1"`) is set in its environment (older inbox WSL ignores `WSL_UTF8`). Zero distros causes `--list --verbose` to exit `-1` (`0xFFFFFFFF`), while `--list --quiet` exits `0` with empty stdout. Non-interactive commands should use `wsl.exe -d <distro> --cd / --exec <abs-path> ...` with `Stdio::null()` stdin and `CREATE_NO_WINDOW`.
2. **Shared VM network namespace & port collisions**: All WSL2 distros for a Windows user run inside **one** shared utility VM and **one** shared Linux network namespace (`CLONE_NEWNET` is never passed when spawning distros). Two WSL2 distros therefore cannot bind the same TCP/UDP port. In NAT mode (`localhostForwarding=true`), `wslrelay.exe` forwards `127.0.0.1`/`0.0.0.0`/`::1`/`::` TCP ports via HvSocket using `SO_REUSEADDR`; colliding with a Windows listener either fails back with `EADDRINUSE` (seccomp mode) or silently misroutes (polling mode). In Mirrored mode (Windows 11 22H2+ only), `GnsPortTracker` synchronously reserves ports exclusively on Windows via HNS (`HCN_PORT_ACCESS_EXCLUSIVE`), preventing collisions unless listed in `experimental.ignoredPorts`.
3. **Bidirectional reachability (NAT vs. Mirrored)**:
   - **Windows → WSL2**: `127.0.0.1:<port>` works in both NAT (default `localhostForwarding=true`) and Mirrored modes.
   - **WSL2 → Windows (pair-back)**: Works seamlessly over `127.0.0.1:<port>` in **Mirrored** mode (IPv4 only; `::1` unsupported; `hostAddressLoopback=true` is only needed for non-loopback host IPs). In default **NAT** mode, `127.0.0.1` inside WSL2 does **not** reach Windows, the Windows gateway IP (`172.x.y.1`) is best-effort sticky rather than guaranteed static, and **Windows Defender Firewall blocks inbound WSL2 → Windows traffic on `vEthernet (WSL)` (Public profile) by default** unless an elevated firewall rule is added.
4. **Hyper-V sockets (`AF_HYPERV` / `AF_VSOCK`)**: Contrary to classic Hyper-V VM rules, **unprivileged Windows user processes CAN both connect to and listen for a WSL2 utility VM over `AF_HYPERV` without Administrator elevation or `HKLM\...\GuestCommunicationServices` registry entries** on both Windows 10 and Windows 11, because WSL configures HCS `DefaultBindSecurityDescriptor` and `DefaultConnectSecurityDescriptor` to grant `FILE_ALL_ACCESS` to `SYSTEM` and the owning user's SID. However, unprivileged callers **must** target the exact per-boot `VmId` (wildcards fail unprivileged), which can only be discovered unprivileged via `wslinfo --vm-id` on modern Store WSL (unavailable on inbox WSL), changes on every VM restart, shares a single VM-global vsock port space across distros, and neither wakes the VM nor prevents idle shutdown.
5. **Lifecycle & idle shutdown**: Modern Store WSL uses a **two-stage** idle shutdown: `[general].instanceIdleTimeout` (**15 s** default per distro after the last registered Windows client exits) followed by `[wsl2].vmIdleTimeout` (**60 s** default for the utility VM after all distros stop; legacy inbox WSL used ~8 s). `systemd` does **not** boot until the first session leader starts (accessing `\\wsl.localhost` does not boot systemd), and **neither `systemd` services nor cleanly daemonized processes keep a distro alive** — WSL checks only registered Windows client handles (`LifetimeManager`) and open Plan 9 file handles. The reliable, zero-config keepalive/wake pattern is for the Windows host process to supervise a hidden `wsl.exe` child launched with `CREATE_NO_WINDOW` (`0x08000000`) and attached to a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job Object.

---

## 1. `wsl.exe` Discovery & Execution Contract

### 1.1 Output Encoding (`UTF-16LE` vs. `WSL_UTF8=1`)

In `WslClient::Main`, `wsl.exe` checks `getenv("WSL_UTF8")` for the **exact** ASCII value `"1"` and configures C runtime text translation on `stdin`, `stdout`, and `stderr` via `_setmode`:

- `WSL_UTF8=1` → `_O_U8TEXT` (UTF-8 with `\r\n` text-mode line endings).
- Absent or any value other than `"1"` (e.g. `"true"`) → `_O_U16TEXT` (UTF-16LE with `\r\n` line endings).

Sources: [`WSL:src/windows/common/WslClient.cpp#L1871-L1880`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1871-L1880), [`WSL:src/windows/common/wslutil.cpp#L1645-L1659`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/wslutil.cpp#L1645-L1659).

**Two critical caveats for parsers:**
1. **Inbox WSL compatibility**: Older inbox `wsl.exe` builds predating `WSL_UTF8` ignore `WSL_UTF8=1` and always emit UTF-16LE for `wsl.exe`-generated messages (`--list`, errors, usage). Defensive parsers should set `WSL_UTF8=1` **and** detect/decode UTF-16LE (presence of NUL bytes or UTF-16LE BOM `FF FE`) as a fallback.
2. **Linux child process I/O is NOT affected by `WSL_UTF8`**: When `wsl.exe` executes a Linux command (`SvcComm::LaunchProcess`), Linux `stdout`/`stderr` bytes are relayed verbatim from the VM HvSocket to the Win32 `STD_OUTPUT_HANDLE` / `STD_ERROR_HANDLE` via `relay::CreateThread` (`ReadFile`/`WriteFile`), bypassing CRT wide-text mode completely. Linux output is always raw bytes (typically UTF-8 with `\n`), whereas `wsl.exe`'s own diagnostics/errors use the CRT encoding. Source: [`WSL:src/windows/common/svccomm.cpp#L484-L487`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L484-L487).

### 1.2 `wsl.exe --list --verbose` Output Format & Localization Stability

`ListDistributionsHelper` enumerates registered distros via `ILxssUserSession::EnumerateDistributions`, sorts the default distro first (`LXSS_ENUMERATE_FLAGS_DEFAULT`), and formats `--list --verbose` (`-l -v`) as:

```cpp
// Format string: "%s %-<maxLength+4>s%-16s%s\n"
// Header:        " ", "NAME", "STATE", "VERSION"
// Row:           ("*" | " "), entry.DistroName, state, std::to_wstring(entry.Version)
```

Sources: [`WSL:src/windows/common/WslClient.cpp#L698-L771`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L698-L771), [`WSL:src/windows/inc/wsl.h#L65-L68`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/inc/wsl.h#L65-L68).

| Property | `wsl.exe --list --verbose` (`-l -v`) | `wsl.exe --list` (without `--verbose`) | `wsl.exe --list --quiet` (`-l -q`) |
|---|---|---|---|
| **Header text** | Hardcoded English `NAME`, `STATE`, `VERSION` (`wsl.h#L66-L68`) | **Localized** (`MessageRegisteredDistrosHeader`) | None |
| **Default marker** | Leading `*` in column 0 (space otherwise); default sorted first | **Localized** `(Default)` suffix (`MessagePrintDistroDefault`) | None (default still sorted first) |
| **State column** | Hardcoded English: `Running`, `Stopped`, `Installing`, `Uninstalling`, `Converting`, `Exporting`, `Compacting` (`WslClient.cpp#L738-L767`) | Omitted | Omitted |
| **Version column** | Literal integer `1` (WSL1) or `2` (WSL2) (`entry.Version`) | Omitted | Omitted |
| **Transitional states included?** | **Yes** (always includes `Installing`, `Uninstalling`, `Converting`, `Exporting`, `Compacting`) | Filtered out unless `--all` is passed (`WslClient.cpp#L774-L782`) | Filtered out unless `--all` is passed |
| **Zero distros exit code** | `-1` (`0xFFFFFFFF`, throws `WSL_E_DEFAULT_DISTRO_NOT_FOUND`, `WslClient.cpp#L717`) | `-1` (`0xFFFFFFFF`, throws `WSL_E_DEFAULT_DISTRO_NOT_FOUND`, `WslClient.cpp#L786`) | **`0`** with empty stdout (`WslClient.cpp#L784-L789`) |

**Parsing guidance for `--list --verbose`:**
- Always skip the header line (`NAME ... STATE ... VERSION`) and strip `\r` / blank lines.
- **Parse each data line from the right**, not by naive whitespace splitting, because imported distro names (`wsl --import "My Distro" ...`) can contain spaces:
  1. Check leading character (`*` = default, space = non-default), then strip leading whitespace.
  2. Split off the final whitespace-delimited token as `VERSION` (`"1"` or `"2"`).
  3. Split off the next-to-last whitespace-delimited token as `STATE` (match against the 7 hardcoded English strings above).
  4. Trim the remaining prefix to obtain the exact `NAME`.
- Note: `--list --running` (without `--quiet`) prints a **localized** `MessageNoRunningDistro()` message and exits `-1` when no distros are running (`WslClient.cpp#L708-L712`), whereas `--list --running --quiet` exits `0` with empty stdout.

### 1.3 Exit Codes & Detecting WSL State (Absent vs. Inbox vs. Store vs. Zero Distros)

`WslMain` initializes `exitCode = -1` (`0xFFFFFFFF` / `4294967295` as an unsigned Win32 `DWORD`) so callers can distinguish `wsl.exe` infrastructure errors from Linux process exit codes (0–255), while `bash.exe` returns `1` on failure ([`WSL:src/windows/common/WslClient.cpp#L1555-L1558`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1555-L1558), [`#L1931-L1936`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1931-L1936)).

On Windows 10 (1903+) and Windows 11, `C:\Windows\System32\wsl.exe` exists even when WSL has **never been installed** (it is an OS inbox stub).

| Host State | `wsl.exe --version` | `wsl.exe --list --verbose` | `wsl.exe --list --quiet` | Notes & Primary Source |
|---|---|---|---|---|
| **WSL not installed** (stub present, neither Store package nor optional feature enabled) | Non-zero (`-1` or `1`; stub prints install guidance / error) | Non-zero (`-1` on Store/lifted with `WSL_E_WSL_OPTIONAL_COMPONENT_REQUIRED` / `WSL_E_OS_NOT_SUPPORTED`, or `1` on inbox stub) | Non-zero (`-1` or `1`) | `SvcComm::SvcComm()` checks `IsWslSupportInterfacePresent()` on pre-Win11 and calls `CoCreateInstance(CLSID_LxssUserSession)` with a 1-minute retry on `ERROR_SERVICE_DOES_NOT_EXIST`/`REGDB_E_CLASSNOTREG` ([`WSL:src/windows/common/svccomm.cpp#L151-L173`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L151-L173)). **Warning:** because `SvcComm` retries COM activation for up to 60 seconds when the service class is unregistered, probes must enforce a caller-side timeout! |
| **Inbox WSL enabled** (Windows Optional Feature only, no Store/MSI WSL update) | Non-zero (`Invalid command line option: --version`) | `0` if ≥1 distro; `-1` if 0 distros (UTF-16LE; ignores `WSL_UTF8=1`) | `0` (empty if 0 distros) | Official docs explicitly prescribe `wsl --version` to distinguish Store/updated WSL (0.64.0+/1.0+) from inbox WSL ([`Docs:systemd.md#L28-L31`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/systemd.md#L28-L31), [`Docs:wsl-config.md#L48`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/wsl-config.md#L48)). |
| **Store / MSI WSL installed, 0 distros** | **`0`** (prints WSL / kernel / WSLg versions) | **`-1`** (`WSL_E_DEFAULT_DISTRO_NOT_FOUND`, no error code printed per `WslClient.cpp#L1949`) | **`0`** (empty stdout) | Running `--version` first cleanly distinguishes "Store WSL installed with 0 distros" from "WSL not installed" or "inbox WSL". |
| **Store / MSI WSL installed, ≥1 distro** | **`0`** | **`0`** (table output) | **`0`** (distro names) | `WslClient.cpp#L715-L771`. |

**32-bit process note:** `wsl.exe` is a 64-bit binary; 32-bit processes on 64-bit Windows must invoke `C:\Windows\Sysnative\wsl.exe` ([`Docs:basic-commands.md#L234`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/basic-commands.md#L234)).

**Suppressing WSL warnings on stderr:** Setting `WSL_DISABLE_WARNINGS=1` (exact string `"1"`) sets `warningsFile = nullptr` inside `WslClient::Main`, preventing `.wslconfig`/networking warnings from mixing with Linux `stderr` ([`WSL:src/windows/common/WslClient.cpp#L1900-L1905`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1900-L1905)).

### 1.4 Clean Non-Interactive Execution in a Specific Distro

To run a non-interactive Linux command cleanly inside a target distro without mutating the default distro or tripping over Windows PATH, login shells, CWD translation, or stdin/console state:

```text
wsl.exe --distribution <DistroName> --cd / --exec /usr/bin/env PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin <cmd> [args...]
```

Verified mechanics behind each flag:
1. **`-d` / `--distribution <Name>`**: Resolves `options.DistroGuid = service.GetDistributionId(name)` for that single invocation only; never modifies the registry default distro ([`WSL:src/windows/common/WslClient.cpp#L1579-L1599`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1579-L1599)).
2. **`--cd /` (or `--cd ~`)**: Sets `options.CurrentWorkingDirectory` directly to a Linux path (`/` or `~`) instead of calling `GetCurrentDirectoryW()` and translating a Windows path through DrvFs (which can stall or fail on UNC/long/unmounted paths) ([`WSL:src/windows/common/WslClient.cpp#L208-L227`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L208-L227), [`WSL:src/windows/common/svccomm.cpp#L46-L56`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L46-L56)).
3. **`-e` / `--exec` (or `--shell-type none`)**: Stops WSL argument parsing immediately and invokes `CommandLineToArgvW` on the remaining arguments, passing `filename = arguments[0]` directly to `CreateLxProcess` without `$SHELL -c` or login-shell `-<shell>` argv[0] mangling ([`WSL:src/windows/common/WslClient.cpp#L82-L108`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L82-L108), [`#L1647-L1664`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1647-L1664), [`#L1811-L1846`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslClient.cpp#L1811-L1846); [`WSL:src/linux/init/init.cpp#L770-L819`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/init.cpp#L770-L819)). Prefer `--exec` over `--shell-type none` if compatibility with older WSL releases is desired. Avoid empty command lines (which default to a login shell, `shellExecOptions.DefaultLogin = true`).
4. **Windows `PATH` isolation**: `CreateProcessArguments` always expands Windows `%PATH%` into `NtPath` ([`WSL:src/windows/common/svccomm.cpp#L83`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L83)), and `LxssCreateProcess::ParseArguments` forwards `NtPath` whenever `interop.enabled` and `interop.appendWindowsPath` (both `true` by default) are set ([`WSL:src/windows/service/exe/LxssCreateProcess.cpp#L63-L66`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/LxssCreateProcess.cpp#L63-L66)). Using an absolute Linux executable path (or wrapping with `/usr/bin/env PATH=...`) prevents slow DrvFs `/mnt/c/...` path walks or broken Windows PATH entries from hijacking command lookup. (Note: `WSLENV` is also translated from the Windows environment because `LXSS_LAUNCH_FLAG_TRANSLATE_ENVIRONMENT` is set by default in `WslClient.cpp#L52`.)
5. **Stdin & Console hygiene**: `SvcComm::LaunchProcess` calls `ConsoleState::SetInteractiveMode()` and spawns a stdin relay thread if `STD_INPUT_HANDLE` is valid ([`WSL:src/windows/common/svccomm.cpp#L296-L326`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L296-L326), [`#L448-L482`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L448-L482)). Always redirect child `stdin` to `NUL` (e.g. `Stdio::null()`) and spawn with `CREATE_NO_WINDOW` (`0x08000000`) so non-interactive invocations never block on parent stdin or alter the parent console's mode.

---

## 2. Shared WSL2 Utility VM Network Namespace & Multi-Distro Port Collisions

### 2.1 One Utility VM, One Shared Network Namespace Across All WSL2 Distros

A Windows user session owns a single WSL2 utility VM (`LxssUserSessionImpl::m_utilityVm`, [`WSL:src/windows/service/exe/LxssUserSession.cpp#L3157-L3190`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/LxssUserSession.cpp#L3157-L3190)). When `mini_init` launches a distribution container (`LxMiniInitMessageLaunchInit`), it clones the child with:

```cpp
CLONE_NEWIPC | CLONE_NEWNS | CLONE_NEWPID | CLONE_NEWUTS | SIGCHLD
```

(plus optional `CLONE_NEWCGROUP` when `wsl2.isolateDistroCgroup=true`). **`CLONE_NEWNET` is never passed.** Source: [`WSL:src/linux/init/main.cpp#L3132`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/main.cpp#L3132), [`#L2387`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/main.cpp#L2387), [`#L4032`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/main.cpp#L4032).

**Consequence:** Every running WSL2 distribution shares the exact same Linux network stack — identical `lo` and `eth0` interfaces, routing tables, IP addresses, and TCP/UDP port tables. Two WSL2 distros **cannot** bind the same `(address, port)` simultaneously; the second distro's `bind()` immediately fails with `EADDRINUSE` in both NAT and Mirrored modes.

### 2.2 `localhostForwarding` Mechanics & Collisions with Windows Listeners (NAT Mode)

When `wsl2.localhostForwarding=true` (the default, [`WSL:src/windows/common/WslCoreConfig.h#L348`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreConfig.h#L348)) in NAT mode:

- **Detection inside Linux**: The `localhost` helper (`src/linux/init/localhost.cpp`) either intercepts `bind()`/`listen()` via seccomp (`GnsPortTracker`) or polls TCP `TCP_LISTEN` sockets via `NETLINK_SOCK_DIAG` **every 1 second** ([`WSL:src/linux/init/localhost.cpp#L196-L252`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/localhost.cpp#L196-L252), [`#L479-L545`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/localhost.cpp#L479-L545)).
- **Scope**: Only **TCP** listeners bound to loopback (`127.0.0.1`, `::1`) or wildcard (`0.0.0.0`, `::`) are forwarded; listeners bound exclusively to a specific interface IP (e.g. `eth0`'s `172.x.y.z`) and UDP sockets are ignored ([`WSL:src/windows/wslrelay/localhost.cpp#L64-L74`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslrelay/localhost.cpp#L64-L74), [`#L98-L143`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslrelay/localhost.cpp#L98-L143)).
- **Transport**: `wslrelay.exe` (launched at medium integrity under the user's restricted token, [`WSL:src/windows/service/exe/WslCoreVm.cpp#L1657-L1665`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslCoreVm.cpp#L1657-L1665)) listens on Windows `127.0.0.1:<port>` / `[::1]:<port>` and tunnels accepted TCP streams over `AF_HYPERV` (`HvSocketPort`) into Linux, where `RunLocalHostRelay` connects to `127.0.0.1:<port>` / `[::1]:<port>` ([`WSL:src/windows/wslrelay/localhost.cpp#L289-L335`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslrelay/localhost.cpp#L289-L335), [`WSL:src/linux/init/localhost.cpp#L255-L374`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/localhost.cpp#L255-L374)).
- **Collision with a Windows process on the same port**: `BindRelayListener` sets `SO_REUSEADDR` (not `SO_EXCLUSIVEADDRUSE`) on its Windows listening socket ([`WSL:src/windows/wslrelay/localhost.cpp#L251-L280`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslrelay/localhost.cpp#L251-L280)).
  - In synchronous seccomp mode (`LxGnsMessagePortMappingRequest`), a host `WSAEADDRINUSE` or `WSAEACCES` failure returns `-LX_EADDRINUSE` to the Linux caller ([`WSL:src/windows/wslrelay/localhost.cpp#L209-L211`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslrelay/localhost.cpp#L209-L211)).
  - In polling mode (`LxGnsMessagePortListenerRelayStart`), the Linux `bind()` has already succeeded inside the VM; `Relay.StartPortListener`'s return code is discarded ([`WSL:src/windows/wslrelay/localhost.cpp#L124-L127`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslrelay/localhost.cpp#L124-L127)), so Windows `localhost:<port>` silently continues hitting the Windows listener — or, if the Windows listener did not set `SO_EXCLUSIVEADDRUSE`, `wslrelay.exe`'s `SO_REUSEADDR` bind can hijack or ambiguously share the port.

### 2.3 `networkingMode=nat` vs. `networkingMode=mirrored` (and `consomme`) on Windows 10 vs. Windows 11

| Dimension | `networkingMode=nat` (Default) | `networkingMode=mirrored` | `networkingMode=consomme` (NAT fallback) |
|---|---|---|---|
| **OS requirement** | Windows 10 (build 18362+) and Windows 11 | **Windows 11 22H2 (build 22621.2359+) only**; requires HNS flow steering (`ComputeNetwork.dll`: `HcnReserveGuestNetworkServicePort*`), Hyper-V Firewall WMI support, guest kernel ≥ 5.10 with seccomp, and IPv6 not disabled via `Tcpip6\Parameters\DisabledComponents=0xFF` ([`Docs:wsl-config.md#L250,L273-L275`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/wsl-config.md#L250), [`WSL:src/windows/service/exe/WslCoreVm.cpp#L2543-L2573`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslCoreVm.cpp#L2543-L2573), [`WSL:src/windows/common/WslCoreNetworkingSupport.cpp#L107-L137`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreNetworkingSupport.cpp#L107-L137)) | Store WSL 2.3.25+ (automatic fallback when NAT network creation fails; requires virtio; [`Docs:wsl-config.md#L250`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/wsl-config.md#L250), [`WSL:src/windows/service/exe/WslCoreVm.cpp#L641-L653`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslCoreVm.cpp#L641-L653)) |
| **Behavior on Windows 10** | Active default | **Not supported** — `ValidateNetworkingMode()` emits a warning and downgrades to `nat` (`WslCoreVm.cpp#L2567-L2572`) | Supported if virtio is enabled |
| **`localhostForwarding`** | Active (`wslrelay.exe` TCP-only relay) | **Ignored** (warning emitted if explicitly set; native loopback mirroring replaces it, `WslCoreVm.cpp#L2578-L2581`) | Active if enabled (`WslCoreVm.cpp#L684`) |
| **Port collision with Windows host** | Best-effort via `wslrelay.exe` (`SO_REUSEADDR`; silent misrouting possible in poll mode) | **Strictly synchronized** via seccomp `GnsPortTracker` → `HcnReserveGuestNetworkServicePort(..., HCN_PORT_ACCESS_EXCLUSIVE, ...)` ([`WSL:src/windows/service/exe/WslCoreGuestNetworkService.cpp#L285-L380`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslCoreGuestNetworkService.cpp#L285-L380)); colliding Linux `bind()` returns `EADDRINUSE` unless port is in `experimental.ignoredPorts` (and guest ephemeral binds in the host ephemeral range are capped at 50%) | Via localhost relay |
| **Hyper-V Firewall** | Optional on Win11 22H2+ (requires Hyper-V Firewall v2 / `MSFT_NetFirewallHyperVProfile`; disabled on v1/Win10, [`WSL:src/windows/common/NatNetworking.cpp#L138-L157`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/NatNetworking.cpp#L138-L157)) | **Mandatory** (`WslCoreConfig.cpp#L156-L159, L397-L399`; `WslCoreVm.cpp#L2567`) | N/A |
| **Runtime detection inside WSL2** | `wslinfo --networking-mode` prints `nat` | `wslinfo --networking-mode` prints `mirrored` | `wslinfo --networking-mode` prints `consomme` |

Source for `wslinfo --networking-mode`: [`WSL:src/linux/init/wslinfo.cpp#L86-L115`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/wslinfo.cpp#L86-L115) (introduced in WSL 2.0.4).

---

## 3. Bidirectional Reachability (Windows ↔ WSL2)

### 3.1 Reachability Matrix

| Direction | NAT Mode (`networkingMode=nat`, default) | Mirrored Mode (`networkingMode=mirrored`, Win11 22H2+) |
|---|---|---|
| **Windows → WSL2** | **Via `127.0.0.1:<port>` (or `[::1]:<port>`)**: Works out-of-the-box when `localhostForwarding=true` (default) and Linux binds `127.0.0.1`/`0.0.0.0`/`::1`/`::` ([`Docs:networking.md#L60-L62`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/networking.md#L60-L62)).<br>**Via VM IP (`172.x.y.z:<port>`)**: Works when Linux binds `0.0.0.0` or the VM IP; required if `localhostForwarding=false`. Query via `wsl.exe -d <distro> --exec hostname -I` ([`Docs:networking.md#L22-L34`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/networking.md#L22-L34)). | **Via `127.0.0.1:<port>`**: Works natively via mirrored loopback (`loopback0`, [`WSL:src/windows/service/exe/WslMirroredNetworking.cpp#L1985-L2003`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslMirroredNetworking.cpp#L1985-L2003)). **IPv6 `::1` is NOT supported** ([`Docs:networking.md#L130`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/networking.md#L130)).<br>**Via host's non-loopback IPv4**: Requires `[experimental] hostAddressLoopback=true` (default `false`, [`Docs:wsl-config.md#L301`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/wsl-config.md#L301)). |
| **WSL2 → Windows (pair-back)** | **`127.0.0.1` DOES NOT REACH WINDOWS.**<br>Must connect to the Windows host gateway IP (`ip route show \| grep -i default \| awk '{print $3}'`, e.g. `172.x.y.1`, [`Docs:networking.md#L64-L75`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/networking.md#L64-L75)).<br>**Two hard blockers**: (1) Windows server must bind `0.0.0.0` or the `vEthernet (WSL)` IP (cannot stay loopback-only); (2) **Windows Defender Firewall blocks inbound connections on `vEthernet (WSL)` by default** (see §3.3). | **Via `127.0.0.1:<port>`**: Works natively out-of-the-box without firewall changes and without `hostAddressLoopback=true` ([`Docs:networking.md#L54,L130`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/networking.md#L54)). **IPv6 `::1` is NOT supported.**<br>**Via host's non-loopback IPv4**: Requires `[experimental] hostAddressLoopback=true` ([`WSL:src/windows/service/exe/WslMirroredNetworking.cpp#L1110-L1316`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslMirroredNetworking.cpp#L1110-L1316)). |

### 3.2 IP Stability Across WSL Restarts, Reboots, and Sleep

- **NAT mode**: Modern Store WSL persists the allocated NAT subnet (`NatNetwork`), host gateway (`NatGatewayIpAddress`) under `HKLM\...\Lxss`, and guest IP (`NatIpAddress`) under `HKCU\...\Lxss` ([`WSL:src/windows/common/WslCoreConfig.cpp#L23-L25,L217-L232,L500-L514`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreConfig.cpp#L217-L232)), and tries to recreate the HNS network and endpoint with those cached addresses ([`WSL:src/windows/common/NatNetworking.cpp#L215-L321,L624-L664`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/NatNetworking.cpp#L215-L321)). **However, stability is best-effort, NOT guaranteed:**
  - If HNS rejects the cached range (reboot, HNS reset, conflict, or Docker subnet collision via `IsAcceptableNetworkRange`), WSL clears `NatNetwork`/`NatGateway` and allocates a new subnet and IP (`NatNetworking.cpp#L295-L321,L657-L663,L837-L843`).
  - Toggling `wsl2.firewall` switches between two distinct HNS network GUIDs and adapter names — `"WSL"` (`{b95d0c5e-...}`) vs. `"WSL (Hyper-V firewall)"` (`{790e58b4-...}`) ([`WSL:src/windows/common/WslCoreNetworkingSupport.h#L155-L156,L384-L392`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreNetworkingSupport.h#L155-L156)).
  - Older inbox WSL regenerated a random subnet/IP on every VM/host reboot.
  - Across sleep/hibernate, the VM's active HNS endpoint keeps its IP while the VM remains alive; if the VM shuts down and restarts, the best-effort cache applies.
- **Mirrored mode**: Linux mirrors the host's active NIC IP addresses (which change with DHCP/Wi-Fi/VPN), while `127.0.0.1` is always stable.

**Design consequence:** Never persist a NAT guest or gateway IP as a durable peer address. Prefer `127.0.0.1` (when applicable) or resolve endpoints dynamically at wake/connect time.

### 3.3 Windows Defender Firewall & Hyper-V Firewall Impact

1. **NAT mode — WSL2 → Windows is blocked by default**:
   - The NAT virtual switch (`vEthernet (WSL)` or `vEthernet (WSL (Hyper-V firewall))`) is treated by Windows as a non-loopback network adapter (by default categorized under the **Public** firewall profile, whose default inbound action is **Block**).
   - Inspecting `WslCoreFirewallSupport.cpp` confirms that WSL's **only** automatic Windows host inbound firewall rule in NAT mode is `WSLCore SharedAccess Allow Rule` for **UDP port 53** (the SharedAccess DNS proxy) ([`WSL:src/windows/common/WslCoreFirewallSupport.cpp#L836-L845`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreFirewallSupport.cpp#L836-L845)).
   - Consequently, TCP connections initiated from WSL2 to the Windows gateway IP (`172.x.y.1:<port>`) are silently dropped by Windows Defender Firewall unless an Administrator creates an inbound host rule (e.g. `New-NetFirewallRule` targeting the executable, port, or `vEthernet (WSL)` interface).
2. **Hyper-V Firewall (Windows 11 22H2+, WSL 2.0.9+, `wsl2.firewall=true` default)**:
   - Applies to traffic entering/leaving the WSL2 VM under `VMCreatorId = {40E0AC32-46A5-438A-A0B2-2B479E8F2E90}` ([`WSL:src/windows/common/WslCoreNetworkingSupport.h#L153`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreNetworkingSupport.h#L153), [`Docs:networking.md#L135-L146,L158-L163`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/networking.md#L135-L146)).
   - WSL automatically enables `DefaultLoopbackPolicy = FirewallAction::Allow` (`ConfigureHyperVFirewallLoopbackAllow`), which permits Windows ↔ WSL2 `127.0.0.1` loopback traffic in Mirrored mode, plus default inbound rules for ICMPv4/ICMPv6 and mDNS UDP 5353 ([`WSL:src/windows/common/WslCoreConfig.cpp#L518-L523`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreConfig.cpp#L518-L523), [`WSL:src/windows/common/WslCoreFirewallSupport.cpp#L101-L144,L449-L453`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreFirewallSupport.cpp#L101-L144)).
   - Non-loopback inbound LAN connections to WSL2 in Mirrored mode remain blocked by default unless an Administrator configures `Set-NetFirewallHyperVVMSetting` or `New-NetFirewallHyperVRule` (`Docs:networking.md#L135-L146`).

**Implication for Shaman pair-back:** Assuming NAT mode (which is the default on all Windows 10 machines and unconfigured Windows 11 machines), **WSL2 cannot reliably dial back to a Windows TCP server without Administrator firewall configuration and non-loopback host binding**. Designs must either avoid requiring WSL2 → Windows NAT TCP connections (e.g., drive pairing/RPC from Windows → WSL2, use a multiplexed bidirectional channel initiated from Windows, bridge via `wsl.exe` stdio, or use `AF_HYPERV` on Store WSL).

---

## 4. Hyper-V Sockets (`AF_HYPERV` / `AF_VSOCK`) vs. TCP

### 4.1 Security Model: Unprivileged Access Without Registry Writes (WSL2 HCS VM vs. Classic Hyper-V VM)

Official Hyper-V documentation ([Make your own integration services](https://learn.microsoft.com/en-us/virtualization/hyper-v-on-windows/user-guide/make-integration-service)) states that classic Hyper-V VMs require an Administrator to register service GUIDs under:

```text
HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices\<ServiceId>
```

**WSL2 does NOT inherit this restriction.** Because WSL2 runs as a Host Compute Service (HCS) utility VM rather than a WMI-managed Hyper-V VM, `WslCoreVm::Initialize` creates the VM through `HcsVirtualMachineBackend::Create`, which explicitly configures HCS's `HvSocketSystemConfig` security descriptors:

```cpp
// src/windows/common/HcsVirtualMachineBackend.cpp:437-443
const auto securityDescriptor = std::format(L"D:P(A;;FA;;;SY)(A;;FA;;;{})", userSid.get());
auto& hvSocket = configuration.Settings.VirtualMachine.Devices.HvSocket.HvSocketConfig;
hvSocket.DefaultBindSecurityDescriptor = securityDescriptor;
hvSocket.DefaultConnectSecurityDescriptor = securityDescriptor;
```

Sources: [`WSL:src/windows/service/exe/WslCoreVm.cpp#L349-L355`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/WslCoreVm.cpp#L349-L355), [`WSL:src/windows/common/HcsVirtualMachineBackend.cpp#L435-L443`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/HcsVirtualMachineBackend.cpp#L435-L443), [`WSL:src/windows/common/hcs_schema.h#L418-L429`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/hcs_schema.h#L418-L429).

Verified facts:
- **No Administrator elevation & no HKLM registry writes required**: `DefaultBindSecurityDescriptor` and `DefaultConnectSecurityDescriptor` grant `FILE_ALL_ACCESS` (`FA`) to `SYSTEM` (`SY`) and **the owning unprivileged Windows user's SID** (`userSid`) for unlisted services on that VM. `microsoft/WSL` contains **zero** references to `GuestCommunicationServices`, and its own unprivileged medium-integrity `wslrelay.exe` connects directly to arbitrary Linux `AF_VSOCK` ports via `hvsocket::Connect` (`WslCoreVm.cpp#L1661-L1665`, [`WSL:src/windows/common/hvsocket.cpp#L22-L116`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/hvsocket.cpp#L22-L116)).
- **Both Windows 10 and Windows 11**: Lines 435–443 of `HcsVirtualMachineBackend.cpp` have **no** `IsWindows11OrAbove()` gate; the same SDDL applies on Windows 10 (build 19041+) and Windows 11.
- **Address mapping (`HV_GUID_VSOCK_TEMPLATE`)**: Linux `AF_VSOCK` 32-bit `svm_port` maps into `SOCKADDR_HV.ServiceId` by copying `HV_GUID_VSOCK_TEMPLATE` (`00000000-facb-11e6-bd58-64006a7986d3`) and setting `ServiceId.Data1 = Port` ([`WSL:src/windows/common/hvsocket.cpp#L22-L29`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/hvsocket.cpp#L22-L29)).
- **Both directions work unprivileged when targeting the exact `VmId`**:
  - **Windows → WSL2**: Linux binds `AF_VSOCK` (`VMADDR_CID_ANY`, `port`) ([`WSL:src/linux/init/util.cpp#L313-L323`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/util.cpp#L313-L323)). Unprivileged Windows opens `WSASocket(AF_HYPERV, SOCK_STREAM, HV_PROTOCOL_RAW, ...)`, binds `HV_GUID_WILDCARD`, and calls `ConnectEx`/`connect` with `SOCKADDR_HV { AF_HYPERV, 0, VmId, ServiceId }` (`hvsocket.cpp#L46-L94`).
  - **WSL2 → Windows**: Unprivileged Windows binds `SOCKADDR_HV { AF_HYPERV, 0, VmId, ServiceId }` and calls `listen()` (`hvsocket.cpp#L108-L116`). Linux connects `AF_VSOCK` to `svm_cid = VMADDR_CID_HOST` (`2`) and `svm_port = port` ([`WSL:src/linux/init/util.cpp#L595-L632`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/util.cpp#L595-L632)).

### 4.2 Operational Limitations of `AF_HYPERV` vs. TCP

| Factor | `AF_HYPERV` / `AF_VSOCK` | Loopback TCP (`127.0.0.1`) |
|---|---|---|
| **Requires Admin / HKLM registry?** | **No** (on WSL2 HCS VM, targeting exact `VmId`) | **No** for Windows → WSL2 (both modes) or Mirrored WSL2 → Windows; **Yes** (firewall rule) for NAT WSL2 → Windows |
| **Bypass Windows Defender / Hyper-V Firewall?** | **Yes** — completely bypasses TCP/IP and all firewalls | No (NAT WSL2 → Windows blocked by Windows Defender Firewall; `localhostForwarding=false` breaks NAT Windows → WSL2) |
| **Discovering `VmId` unprivileged** | **Store WSL only**: `wsl.exe -d <distro> --exec wslinfo --vm-id` ([`WSL:src/linux/init/wslinfo.cpp#L136-L154`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/wslinfo.cpp#L136-L154); made independent of env vars in WSL 2.6.1 PR #13318). **Fails on inbox WSL** (no `wslinfo`, and `HcsEnumerateComputeSystems()` requires Administrator elevation per [microsoft/WSL#4131](https://github.com/microsoft/WSL/issues/4131)). | Not needed (`127.0.0.1` is static) |
| **Wildcard binding (`HV_GUID_WILDCARD` / `HV_GUID_CHILDREN`)** | **Does NOT work unprivileged** for WSL2 listeners ([microsoft/WSL#5751](https://github.com/microsoft/WSL/issues/5751)); host listener must bind the exact `VmId` | Standard `127.0.0.1` bind |
| **Address stability across VM restarts** | **Changes every VM boot**: `LxssUserSessionImpl::_CreateVm()` calls `CoCreateGuid(&vmId)` on every VM start ([`WSL:src/windows/service/exe/LxssUserSession.cpp#L3179-L3182`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/LxssUserSession.cpp#L3179-L3182)). Must re-query `VmId` and re-bind host listeners after every VM restart. | `127.0.0.1` is always constant |
| **Multi-distro port namespace** | **VM-global** (shared across all WSL2 distros and WSL internal services; must avoid port collisions) | **VM-global** (shared network namespace; must avoid collisions across distros and Windows) |
| **Wakes VM / prevents idle shutdown?** | **No** — not tracked by `LifetimeManager` | **No** — not tracked by `LifetimeManager` |
| **Stack / tooling complexity** | High: custom Winsock `AF_HYPERV` connector/listener + Linux `AF_VSOCK` listener + custom HTTP/TLS transport wiring | Low: standard `tokio::net::TcpStream` / `reqwest` / `axum` / `hyper` |

---

## 5. WSL2 VM Idle Shutdown & Background Process Survival

### 5.1 Two-Stage Idle Shutdown Architecture (`instanceIdleTimeout` + `vmIdleTimeout`)

Modern Store WSL does **not** use a single 8-second timer. It enforces a **two-stage** idle shutdown controlled by `%UserProfile%\.wslconfig`:

1. **Stage 1 — Per-distro idle timeout (`[general].instanceIdleTimeout`, default `15000` ms = 15 s)**:
   - Introduced in WSL 2.5.4 (2025-03-26); default `15 * 1000` ms ([`WSL:src/windows/common/WslCoreConfig.h#L363`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreConfig.h#L363), [`Docs:wsl-config.md#L283`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/wsl-config.md#L283)).
   - Every Windows process that opens/launches a distro through `ILxssUserSession::CreateInstance` (without `LXSS_CREATE_INSTANCE_FLAGS_IGNORE_CLIENT`) has its Win32 process handle registered in `LifetimeManager` ([`WSL:src/windows/service/exe/LxssUserSession.cpp#L2973-L2987`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/LxssUserSession.cpp#L2973-L2987)).
   - `LifetimeManager` attaches a threadpool wait (`SetThreadpoolWait`) to each client process handle. When the **last** Windows client process for that distro exits, `LifetimeManager::s_OnClientProcessTerminated` arms a threadpool timer for `InstanceIdleTimeout` ([`WSL:src/windows/service/exe/Lifetime.cpp#L216-L228`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/Lifetime.cpp#L216-L228)).
   - When the timer fires, `LxssUserSessionImpl::_TerminateInstanceInternal` calls `WslCoreInstance::RequestStop(force=false)` ([`WSL:src/windows/service/exe/LxssUserSession.cpp#L3958-L4005`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/LxssUserSession.cpp#L3958-L4005)). If `RequestStop` returns `false`, `LifetimeManager::s_OnTimeout` re-queues the check (`Lifetime.cpp#L282-L294`). Setting `instanceIdleTimeout=-1` disables distro idle termination.

2. **Stage 2 — Utility VM idle timeout (`[wsl2].vmIdleTimeout`, default `60000` ms = 60 s)**:
   - Default `60 * 1000` ms ([`WSL:src/windows/common/WslCoreConfig.h#L362`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/WslCoreConfig.h#L362), [`Docs:wsl-config.md#L248`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/wsl-config.md#L248); Windows 11 setting — legacy inbox WSL used ~8 s, referenced as "the 8 second rule" in `Docs:wsl-config.md#L20-L26`).
   - Whenever a WSL2 distro stops, `_VmCheckIdle()` checks `_VmIsIdle()` (true iff **zero** WSL2 distros remain running and `m_lockedDistributions` is empty) and arms `m_vmTerminationTimer` for `VmIdleTimeout` ([`WSL:src/windows/service/exe/LxssUserSession.cpp#L4001-L4004,L4228-L4269`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/service/exe/LxssUserSession.cpp#L4228-L4269)).
   - When `m_vmTerminationTimer` fires, `_VmIdleTerminate()` tears down the HCS utility VM (`LxssUserSession.cpp#L4250-L4309`). Setting `vmIdleTimeout=-1` keeps the VM alive until `wsl.exe --shutdown` or `WslService` stops.

### 5.2 When `systemd` Starts & Why Background / `systemd` Daemons Do NOT Keep WSL2 Alive

1. **Deferred `systemd` boot**: When `[boot] systemd=true` is enabled in `/etc/wsl.conf` (now the default on modern Ubuntu WSL images, [`Docs:systemd.md#L12,L24`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/systemd.md#L12)), WSL `init` forks early during distro creation, **but PID 1 blocks on `BootStartReadSocket` until the first session leader is created (`LxInitMessageStartDistroInit`)**:
   > *"Wait to boot the distro init process until the first session leader has been created. This ensures that the entire boot is not done when a distro is trigger-started by accessing `\\wsl.localhost`."*
   — [`WSL:src/linux/init/init.cpp#L2478-L2494`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/init.cpp#L2478-L2494).
   Consequently, `systemd` never starts at Windows boot or on `\\wsl.localhost` access; it boots only when a Windows client creates a WSL session (e.g. `wsl.exe -d <distro> ...`).

2. **Idle shutdown ignores `systemd` services and cleanly daemonized processes**:
   - When `WslCoreInstance::RequestStop(force=false)` sends `LxInitMessageTerminateInstance`, Linux `InitTerminateInstance` checks **only** `StopPlan9Server(Force, Config)` (whether Windows holds open Plan 9 file handles over `\\wsl.localhost`) ([`WSL:src/linux/init/init.cpp#L2874-L2895`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/init.cpp#L2874-L2895)).
   - If Plan 9 stops, `InitTerminateInstanceInternal` runs `systemctl poweroff` (waiting up to `boot.initTimeout`, default 10 s) and then unconditionally calls `reboot(RB_POWER_OFF)` ([`WSL:src/linux/init/init.cpp#L2898-L2958`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/linux/init/init.cpp#L2898-L2958)).
   - Official documentation explicitly confirms: **"systemd services will NOT keep your WSL instance alive"** ([`Docs:systemd.md#L92`](https://github.com/MicrosoftDocs/WSL/blob/526e57752f7241dc7e98f14b1033905e8e675587/WSL/systemd.md#L92)).

3. **Why backgrounded `wsl.exe` processes *sometimes* appear to stay alive (and why it is fragile)**:
   - When `wsl.exe` launches a Linux process with interop enabled (`LXSS_LAUNCH_FLAG_ENABLE_INTEROP`), `wsl.exe` spawns a companion hidden `wslhost.exe` (`SW_HIDE`, [`WSL:src/windows/common/helpers.cpp#L144-L166`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/helpers.cpp#L144-L166)) that calls `service->CreateInstance(&distroId, ...)` — **registering `wslhost.exe` itself in `LifetimeManager`** ([`WSL:src/windows/wslhost/main.cpp#L224-L232`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/wslhost/main.cpp#L224-L232), [`WSL:src/windows/common/svccomm.cpp#L494-L501`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/svccomm.cpp#L494-L501)).
   - After `wsl.exe` exits, `wslhost.exe` loops on the Linux interop HvSocket (`VmModeWorkerThread`, `wslhost/main.cpp#L242-L260`). If a backgrounded Linux child keeps the inherited interop fd open, `wslhost.exe` stays alive and pins the distro open.
   - **Why you cannot rely on this**: If the daemon is launched by `systemd`, OR closes inherited file descriptors (standard daemonization), OR the distro has `[interop] enabled=false` in `/etc/wsl.conf`, no `wslhost.exe` interop channel remains open, and the distro shuts down after `InstanceIdleTimeout` (15 s).

### 5.3 Reliable Patterns for Waking & Keeping a WSL2 Server Alive from Windows (No Console Window)

| Pattern | Wakes stopped VM & distro? | Survives `instanceIdleTimeout` & `vmIdleTimeout`? | Works with `systemd=true`, `systemd=false`, AND `interop=false`? | Mutates user `.wslconfig` / `wsl.conf`? | Visible console window? | Verdict |
|---|---|---|---|---|---|---|
| **A. Supervised hidden `wsl.exe` child with `CREATE_NO_WINDOW`** (`0x08000000`) + Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) | **Yes** (spawning `wsl.exe -d <distro> ...` wakes VM, boots distro/systemd, and runs server/keeper) | **Yes** — `wsl.exe`'s Win32 process handle stays registered in `LifetimeManager` for its entire lifetime (`LxssUserSession.cpp#L2978-L2986`) | **Yes** — independent of `systemd`, `interop`, and idle timeout settings | **No** | **None** (`CREATE_NO_WINDOW` prevents console creation; companion `wslhost.exe` uses `SW_HIDE`, `helpers.cpp#L165`) | **Recommended** |
| **B. `systemd` unit + `instanceIdleTimeout=-1` / `vmIdleTimeout=-1`** | **No** (still requires a `wsl.exe` session to boot `systemd` after reboot) | Only if user edits `.wslconfig` and restarts WSL (`wsl --shutdown`) | Fails when `systemd=false` | **Yes** (global `.wslconfig` + `/etc/wsl.conf`) | N/A | **Not recommended** |
| **C. Backgrounded daemon relying on inherited `wslhost.exe` interop fd** | Initial `wsl.exe` wakes distro | Fragile — breaks if fd is closed or `interop.enabled=false` | **No** (fails with `interop=false` or clean daemonization) | **No** | None if `wsl.exe` used `CREATE_NO_WINDOW` | **Fragile — avoid** |
| **D. Holding an open file handle on `\\wsl.localhost\<distro>\...`** | Starts distro init, **does NOT boot `systemd`** (`init.cpp#L2478-L2481`) | Blocks `StopPlan9Server` (hacky; retries every 15s) | Breaks `systemd`-dependent workloads | **No** | None | **Hack — avoid** |

**Win32 details for Pattern A:**
- Pass `CREATE_NO_WINDOW` (`0x08000000`, [Microsoft Learn: Process Creation Flags](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags)) in `CreateProcessW`'s `dwCreationFlags` (in Rust: `std::os::windows::process::CommandExt::creation_flags(0x08000000)`).
- Redirect `stdin` to `NUL` (`Stdio::null()`) and pipe or sink `stdout`/`stderr`.
- Assign the child `wsl.exe` process to a Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` (the exact pattern WSL itself uses in [`WSL:src/windows/common/helpers.cpp#L289-L299`](https://github.com/microsoft/WSL/blob/b2145a3f8a0472632fe75cec28bd3109cb6ee9c3/src/windows/common/helpers.cpp#L289-L299)) so that if the Windows Shaman server exits or crashes, the anchor `wsl.exe` terminates cleanly and WSL's normal idle-shutdown lifecycle resumes.
- Running the Linux `shaman` server directly as the foreground process of that `wsl.exe -d <distro> --cd / --exec ...` child (or running a lightweight keepalive anchor alongside it) gives deterministic startup readiness, clean crash detection via `wsl.exe` exit status, and automatic distro/VM keepalive with zero console flicker.
