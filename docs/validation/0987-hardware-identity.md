# Hardware-backed server identity keys (#987)

Last passed: **not yet performed**, against no version on any platform.

These are the steps for real hardware on each platform, for whoever has the machines to run them. Passing them is the
sign-off for the first release that keeps a new server identity key in hardware by default (ADR-0096, ADR-0097). They
were written from documentation, from the research and spikes behind those ADRs, and from tests that never touch a real
Secure Enclave or TPM, and no result below has been observed. Replace each `not yet performed` with what was seen, the
date, and the OS and Shaman versions, and the line above with the same.

What tests already cover: `src/serving/identity.rs`, `src/identity_admin.rs` and `src/serving/hardware.rs` drive every
choice of where a key is kept, every failure and its classification, and live `rotate` and `reset` against fake hardware;
`src/serving/hardware/windows.rs` drives a fake CNG and `src/serving/hardware/linux.rs` a fake TPM; CI runs the Linux
backend and a live rotate and reset against `swtpm`, the Secure Enclave of a `macos-15` runner, and the Windows probe on
runners without a TPM. What only real hardware can show is whether each platform does what those tests and fakes assume
of it, and those assumptions are what the steps below check. Rows marked **CI** are seen in the first CI run of
`.github/workflows/build.yml` rather than on a machine of your own; record the run.

Use a release build, installed and run as it ships, never through Cargo: a debug build, or anything `cargo run`,
`cargo test` or `cargo nextest run` starts, keeps its key in a file and never asks the hardware anything. Run on a channel
of its own, `export SHAMAN_CHANNEL=hardware-identity-check`, and leave `SHAMAN_IDENTITY_STORE` unset unless a step sets
it. Have a client on another machine to pair with, and a relay to log in at.

## Every platform

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | A local-only server never asks the hardware anything | On a fresh channel, start a client and chat without `/serve`, `/pair`, `/connect` or `/relay`: `shaman server status` says `Identity: not created yet`, no hardware error or prompt appears, and the log mentions no Secure Enclave or TPM | not yet performed |
| 2 | The first use makes a hardware-backed key | Open `/serve` and start serving: `shaman server status` says `Identity: hardware-backed (Secure Enclave)` or `(TPM 2.0)`, and `shaman server identity status --json` says the same backing and fingerprint. `server-identity.json` in the data directory names `macos_secure_enclave`, `windows_tpm` or `linux_tpm`, and no `server-identity.pk8` is there | not yet performed |
| 3 | The hardware key carries a pairing and a relay login | Pair the other machine by an invite and log in at the relay: both work, and keep working after `shaman server stop` and a fresh start | not yet performed |
| 4 | An upgrade keeps a software key | On a channel an earlier release served on, with a key in the platform credential store or the file: after upgrading, its pairings and relay logins still work, and the log warns once per start that the key is not hardware-backed | not yet performed |
| 5 | A software key raises one notice where hardware could keep it | As in 4, on a machine whose hardware is available: one notice offers to move to hardware, in the TUI and the desktop app alike. `/serve` and `shaman server status` say `software-backed (… — not hardware-backed)`. Dismiss it with `d` in `/serve` (don't remind me again), restart the server: it stays dismissed for that key | not yet performed |
| 6 | Move to hardware cuts over live | In `/serve`, Move to hardware with a peer, a remote and a relay login: the confirmation counts each exactly. While a turn runs in another client, confirm: the turn finishes, the client stays attached, the server's pid is unchanged, `shaman server status` says `hardware-backed`, `server-identity-policy.json` no longer allows software, `relays.json` keeps each relay with its serve-through choice but no login, and a new pairing and relay login work under the new key | not yet performed |
| 7 | `rotate` and `reset` ask before they end anything | `shaman server identity rotate` and `shaman server identity reset` without `--yes` print how many peers, remotes and relay logins would end, and exit nonzero, changing nothing. `reset --yes` ends every pairing and relay login, leaves no marker, and serving stays stopped until the next use makes a key | not yet performed |
| 8 | No hardware: a fallback is offered, never taken | On a VM with no Secure Enclave or TPM, `/serve` says why, and offers the strongest software tier with its warning. Choosing it writes `allow_software` to `server-identity-policy.json` alone, never to a config document, and serving starts. `shaman server identity require-hardware` clears the choice and the existing key goes on working | not yet performed |
| 9 | `SHAMAN_IDENTITY_STORE` forces one store | On the VM in 8, `SHAMAN_IDENTITY_STORE=hardware` fails cleanly with no key made in software. `=system` and `=file` each keep a new key only there, warning that it is not hardware-backed | not yet performed |

## macOS

On physical Apple silicon, with the Developer ID-signed and notarized bare `shaman` and `Shaman.app`.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | **CI**: the `macos-15` runner has a Secure Enclave | The `Test the Secure Enclave` step: `secure_enclave_is_available` passes and the live Secure Enclave tests run. If it fails as unavailable, the hosted runners have none, and that step needs another runner | passed 2026-12-06 on `macos-15` (commit `37d82d55`, run `47659610931`): `secure_enclave_is_available` and all 7 live `secure_enclave` tests passed |
| 2 | **CI**: the binary links nothing outside the OS | The `Check the macOS binary's linkage` step passes: no `LC_RPATH`, `minos 11.0`, and every dylib under `/usr/lib/` or `/System/Library/` | passed 2026-12-06 on `macos-15` (commit `37d82d55`, run `47659610931`) |
| 3 | The bare binary and the app share one key, with no prompt | Serve from bare `shaman` first, then stop it and serve from `Shaman.app/Contents/Helpers/shaman`, then from a freshly signed upgrade of each at the same path: each signs with the key whose blob is in the login keychain, with no keychain prompt | not yet performed |
| 4 | The developer smoke test passes | With the login keychain unlocked: `cargo nextest run --lib --run-ignored only -E 'test(the_login_keychain_keeps_a_hardware)'` passes and leaves no `ai.shaman.server-identity` item in Keychain Access | not yet performed |
| 5 | A locked keychain over SSH is to be unlocked, not fallen back from | Reboot, do not log in at the screen, and reach the Mac over SSH: `/serve` and `shaman serve invite` say to run `security unlock-keychain`, and the TUI offers no owner-only file. After `security unlock-keychain`, serving starts with the existing key | not yet performed |
| 6 | A key from another Mac is refused for good, never replaced | Copy the data directory and its login keychain item onto a second Mac, as a Time Machine or Migration Assistant restore does: the first use reports the key lost for good (note the `CryptoTokenKit` or `AKSError` code in the log), no new key is made of itself, and the TUI offers Start again with a new identity, after which serving starts | not yet performed |
| 7 | The keystore's refusal reads as `AKSError` | In 6, if the log carries an error from the Apple keystore rather than `CryptoTokenKit`, its domain is exactly `AKSError` and its code `-536362989`, which `crates/shaman-macos-enclave/swift/Enclave.swift` reads as permanent; any other domain or code is reported as a refusal that may be got yet, and that file needs it added | not yet performed |
| 8 | A renamed login keychain is no loss | After a login password reset that leaves `login_renamed_1.keychain-db`: the error says the item is missing and how to put it right, with no Start again with a new identity | not yet performed |
| 9 | launchd's login start brings serving up | With `shaman server install`, log out and in: serving and the relay come up with the existing Secure Enclave key, with no prompt | not yet performed |

## Linux

On a physical TPM 2.0, or a VM with a vTPM, under a real `systemd --user`.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | **CI**: the backend passes against `swtpm` on both architectures | The `Test Linux TPM (swtpm)` step passes on `ubuntu-24.04` and `ubuntu-24.04-arm`, the live rotate and reset test included | passed 2026-12-06 on `ubuntu-24.04` and `ubuntu-24.04-arm` (commit `37d82d55`, run `47659610931`): all 7 `swtpm` tests passed on both |
| 2 | A user outside `tss` is told to join it | As a user `/dev/tpmrm0` refuses (`EACCES`): `/serve` leads with `sudo usermod -aG tss "$USER"`, mentions a udev rule where the device is `0600 root:root`, and offers a software fallback beside it | not yet performed |
| 3 | A `tss` member keeps the key in the TPM with no keyring | After joining `tss` and logging in again over SSH, with no D-Bus session and no Secret Service: the first use makes a `linux_tpm` key and serving starts, with no keyring prompt | not yet performed |
| 4 | The developer smoke test passes | `cargo nextest run --lib --run-ignored only -E 'test(dev_tpmrm0)'` passes on the machine's real `/dev/tpmrm0`, and says which storage key it used | not yet performed |
| 5 | Lingering brings serving up without a session | `loginctl enable-linger $USER`, `shaman server install`, reboot, do not log in: serving and the relay come up under the TPM key | not yet performed |
| 6 | Signing survives a suspend | While serving, suspend the host and resume it: pairings, new TLS handshakes and relay proofs go on signing. Note what the log says of the TPM handle (`TPM_RC_HANDLE`, `EIO`, `ENODEV`, `ENOENT`, `EINVAL` or `EFAULT`) and that the key was loaded again once, not reported lost | not yet performed |
| 7 | A cleared TPM, or another host, is a key lost for good | Clear the TPM (`tpm2_clear`, or the firmware's setting), or copy the data directory to another host: the first use reports `TPM_RC_INTEGRITY` as lost for good, makes no key of itself, and Start again with a new identity recovers | not yet performed |
| 8 | A TPM the firmware turned off is no loss | Turn the TPM off in the firmware and boot: the server says no TPM is there, offers no Start again with a new identity, and serves with the existing key once the TPM is back | not yet performed |

## Windows

On a physical TPM 2.0, and a disposable Hyper-V or QEMU VM with a vTPM for the destructive steps.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | **CI**: the probe finds no TPM on the runners, cleanly | The `Test` step on `windows-2025` and `windows-11-arm` passes `windows_tpm_probe_answers_cleanly_and_finds_none_in_ci`, the probe answering `NTE_DEVICE_NOT_READY` and changing nothing | not yet performed |
| 2 | An unelevated user makes a key with no prompt | From an unelevated shell, the first `/serve` makes a `windows_tpm` key with no UAC or other prompt, kept under `%LOCALAPPDATA%\Microsoft\Crypto\PCPKSP` | not yet performed |
| 3 | The Platform Crypto Provider takes the silent flag and the key's name | In 2, the log does not say the provider refused to create a key silently (`NTE_BAD_FLAGS`), and the key, named `ai.shaman.server-identity/<item>`, opens again after a restart. If it does say so, note it: the key was made without `NCRYPT_SILENT_FLAG`, which must still show nothing. If a name with `/` is refused, note the exact status | not yet performed |
| 4 | The developer smoke test passes | `cargo nextest run --lib --run-ignored only -E 'test(windows_tpm_store_makes)'` passes, and the key it made is gone afterwards | not yet performed |
| 5 | The login start's scheduled task serves silently | With `shaman server install`, log out and in: the `InteractiveToken`, `LeastPrivilege` task brings serving and the relay up with the existing key, with no window or prompt | not yet performed |
| 6 | An SSH network logon is to be put right, not reset | Over Win32-OpenSSH with public-key authentication, a use of the key reports `ERROR_NO_SUCH_LOGON_SESSION` with what to do, and the TUI offers no Start again with a new identity | not yet performed |
| 7 | A cleared vTPM is a key lost for good | In the disposable VM, with a key made, run `Clear-Tpm` and reboot: note the exact status in the log (`NTE_BAD_KEYSET` or `TPM_20_E_INTEGRITY`). The first use reports the key lost for good and makes no key of itself, and Start again with a new identity recovers | not yet performed |
