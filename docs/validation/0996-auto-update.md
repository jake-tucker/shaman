# Automatic updates on real hardware (#996)

Last passed: **not yet performed**, against no release on any platform.

These are the steps for updating real installs on each platform, for whoever has the machines to run them. They are the
sign-off before the first release built for the stable Release Track is published, and they were written before any
such release existed, so no result below has been observed. Replace each `not yet performed` with what was seen, the
date, the OS version and the Shaman versions updated from and to, and the line above with the same.

What the automated suites cover is listed in the spec (#996, Part 4): the manifest's signing and verification, the
updater against a mock release server, every swap and rollback against real binaries on all five targets, and the
macOS signature check against ad hoc signed bundles. What only real hardware shows is how each operating system treats
a real notarized or downloaded release being replaced in place, and what a person sees while it happens. That is what
the steps below check.

## When to run it

- **The whole of it** before publishing the first release built for the stable Release Track.
- **Again, in part,** for a release that changes how an update is applied, how releases are signed (a key rotation
  included), or how the desktop app is packaged: [Before publishing](#before-publishing), then the platform sections
  the change touches, their rollback rows included.
- **Not otherwise.** Any other release is published once `verify-draft` passes on its draft.

## Before publishing

[`docs/release-signing.md`](../release-signing.md), section (c), is the procedure; this records that it was done. Use
the draft about to be published.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | The draft verifies | `cargo run -p shaman-release-manifest -- verify-draft vX.Y.Z`: all ten archives, `manifest.json`, `manifest.json.sig` and `release-notes.json` are there, the manifest verifies against the embedded keys and names all ten, every digest matches, and every attestation traces to the release's run | Passed 2026-12-06 on macOS 27.2.1 (26B131) against `v0.5.5`: signed by `ae89d118f83e5d80`, `release-notes.json` and all 10 archives matched, and all 4 attestations (`manifest.json`, `manifest.json.sig`, `release-notes.json`, macOS `.zip`) verified |
| 2 | The macOS `.zip` is the stapled app | On a Mac, `gh release download` the `.zip`, `ditto -x -k --noqtn` it into an empty directory, then `codesign --verify --deep --strict`, `xcrun stapler validate` and `spctl --assess --type execute -vvv` on the unpacked `Shaman.app` all pass, and `codesign -dv` names `ai.shaman.desktop` and the release's Team ID | Passed 2026-12-06 on macOS 27.2.1 (26B131) against `v0.5.5`: `codesign`, `stapler`, and `spctl` (`Notarized Developer ID`) passed; `Identifier=ai.shaman.desktop`, `TeamIdentifier=645L89QC7B` |
| 3 | Live dry run over local HTTP, macOS | As [The live dry run](../release-signing.md#the-live-dry-run) does, from a desktop install's layout: built with `SHAMAN_APPLE_TEAM_ID=<team id> cargo build --release --features updater-test-override`, served the draft's downloaded assets, and pointed at them with `SHAMAN_TEST_UPDATE_CONFIG`, it finds the release, verifies the signed manifest against the keys it embeds, digest-checks the `.zip`, accepts its Developer ID signature and Team ID, and stages it | Passed 2026-12-06 on macOS 27.2.1 (26B131) (`v0.0.1` -> `v0.5.5`, desktop layout, `SHAMAN_APPLE_TEAM_ID=645L89QC7B`): manifest verified against embedded keys, `.zip` downloaded, digest- and signature-verified, smoke-checked, and staged (`"staged": true`) with no `com.apple.quarantine` |
| 4 | Live dry run over local HTTP, Windows | As above, without `SHAMAN_APPLE_TEAM_ID`: it stages the Windows `.zip` and its staged `shaman.exe --version` runs | not yet performed |
| 5 | Live dry run over local HTTP, Linux | As above: it stages the Linux `.tar.gz` and its staged `shaman --version` runs | not yet performed |
| 6 | A tampered archive is refused | Change one byte of the served archive and check again: the update fails verification, nothing is staged, and the release is not retried until a newer one appears | Passed 2026-12-06 on macOS 27.2.1 (26B131) (`v0.0.1` -> tampered `v0.5.5` macOS desktop `.zip`): `"staged": false`, no archive or app staged, and subsequent polls did not re-download the tampered archive |

## The four checks no documentation settles

The research behind the updater (#950) left these as `[not determined]`: no documentation answers them, and only the
operating system can. The first, App Management, takes three rows, one for each way the Server can have been started.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | macOS 15 App Management, from the desktop app | With `/Applications/Shaman.app` installed from the `.dmg` and its Server started by the app, update from the app's Software update: it completes with no App Management prompt and no denial | not yet performed |
| 2 | macOS 15 App Management, with a Server started at login | As above, with the Server started by `launchd` at login (`shaman server install`, log out and in) before the app opens. Note whether a prompt appears, and which app it names | not yet performed |
| 3 | macOS 15 App Management, from Terminal.app | With the Server started by a TUI in Terminal.app, run `shaman update` there. Note whether macOS denies it. If it does, the update stops before replacing anything, `Shaman.app` is unchanged, and the message says to update from inside the desktop app, grant App Management in System Settings, or re-run `install.sh` | not yet performed |
| 4 | macOS 15 leaves downloads unquarantined | Install `Shaman.app` from a `.dmg` downloaded in a browser, so the app itself was quarantined, and confirm `plutil -extract LSFileQuarantineEnabled raw /Applications/Shaman.app/Contents/Info.plist` finds no such key. Let it stage an update: `xattr -l` on the archive under `<data_dir>/updates/staged/<version>/` lists no `com.apple.quarantine`, and after it is applied `xattr -lr /Applications/Shaman.app` lists none either | not yet performed |
| 5 | Windows 11 Smart App Control, in Enforcement mode | On a Windows 11 install with Smart App Control on and enforcing (Windows Security > App & browser control), let the desktop app stage an update. If the staged `shaman.exe --version` is blocked, record the exact error code, and confirm the update stopped before touching the install: `Get-FileHash` of `shaman.exe` and `shaman-desktop.exe` in `%LOCALAPPDATA%\Programs\shaman` is unchanged and the failure is shown | not yet performed |
| 6 | Windows 10 and 11 show no console window | Apply an update from the desktop app, recording the screen, once with Windows Console Host and once with Windows Terminal as the default terminal application (Settings > System > For developers > Terminal), on Windows 10 and on Windows 11: no console window appears, however briefly | not yet performed |

## macOS

On a physical Apple Silicon Mac, with the notarized `Shaman.app` in `/Applications` and the bare `shaman` from
`install.sh` in `~/.local/bin`, each updated from the release before.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | The desktop app updates itself | From Software update, Update & restart: the app closes, opens again on the new version, and every Session is still there | not yet performed |
| 2 | Terminal.app updates the bare `shaman` | `shaman update` in Terminal.app: it says what will restart, asks, and finishes with `shaman --version` on the new version | not yet performed |
| 3 | The keychain asks nothing | Through both updates, no "wants to use your confidential information" prompt appears, and `/serve` shows the same identity fingerprint as before | not yet performed |
| 4 | The Dock and Finder see the new version | The Dock icon is right after the relaunch, and Finder's Get Info on `Shaman.app` shows the new version | not yet performed |
| 5 | `~/.local/bin/shaman` is left as it was | It is still there and still runs; where it was a link into `Shaman.app` it still points there, and where there was none, none was made | not yet performed |
| 6 | Login start keeps going | With login start installed, `launchctl print gui/$(id -u)/ai.shaman.server.<channel>` lists the Keeper running after the update, the Server it watches is the new build, and killing that Server brings another up | not yet performed |
| 7 | A forced failure rolls back | See [Rolling back](#rolling-back) | not yet performed |

## Windows

On Windows 10 and on Windows 11, with the desktop app installed by `install.ps1`, a TUI open in a terminal, and login
start installed (`shaman server install`), each updated from the release before.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | No elevation is asked for | Update from the desktop app with the TUI open: no UAC prompt appears | not yet performed |
| 2 | The desktop app relaunches | It closes and opens again on the new version, with every Session there | not yet performed |
| 3 | The open TUI hands over | It exits saying Shaman was updated and to run `shaman` again, and `shaman` started again is the new version | not yet performed |
| 4 | The Start menu shortcut is kept | `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Shaman.lnk` is the same file and still opens the app, and a notification still shows the app's icon | not yet performed |
| 5 | Nothing old is left behind | After the next start of `shaman` or the desktop app, `Get-ChildItem -Force %LOCALAPPDATA%\Programs\shaman` lists no `.shaman*.old.*` or `.app-icon-256.old.*` file | not yet performed |
| 6 | Login start keeps going | The Keeper the Scheduled Task started is still running, and killing the new Server brings another up | not yet performed |
| 7 | A forced failure rolls back | See [Rolling back](#rolling-back) | not yet performed |

## Linux

Under a real desktop session and a real `systemd --user`, not a container, with the desktop app and `shaman` installed
by `install.sh` and login start installed, each updated from the release before.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | The desktop app updates itself on X11 | Update & restart in an X11 session: the app closes and opens again on the new version | not yet performed |
| 2 | The desktop app updates itself on Wayland | As above, in a Wayland session | not yet performed |
| 3 | The launcher is refreshed | `$XDG_DATA_HOME/applications/ai.shaman.desktop.desktop` passes `desktop-file-validate`, its `Exec=` names the installed `shaman-desktop`, the icons under `$XDG_DATA_HOME/icons/hicolor` match the new release's, and the desktop's launcher shows the app | not yet performed |
| 4 | Login start is left alone | `systemctl --user status shaman-server-<channel>` shows the Keeper active with the same main PID through the update, and killing the new Server brings another up | not yet performed |
| 5 | A read-only launcher directory is no failure | With `$XDG_DATA_HOME/applications` made read-only, an update still completes, and only the launcher is left as it was | not yet performed |
| 6 | A forced failure rolls back | See [Rolling back](#rolling-back) | not yet performed |

## Rolling back

On each platform, make the new version fail its health check while it is applied over a real install's layout.

A build for the stable Release Track ignores `SHAMAN_TEST_UPDATE_CONFIG`, so this cannot be done between real
releases. Both builds must be override builds, made as [Before publishing](#before-publishing) makes its dry runs:
with `--features updater-test-override`, or with `SHAMAN_RELEASE_TRACK` unset. Install one at the real install's
paths, and serve the other over local HTTP as the update. On macOS, either sign both with the release's Developer ID
or build both without `SHAMAN_APPLE_TEAM_ID`, which leaves the signature check out. Record each installed binary's
SHA-256 before updating.

In `SHAMAN_TEST_UPDATE_CONFIG`, shaped as [The live dry run](../release-signing.md#the-live-dry-run) documents, give
the target binary's build identity the `fault_mode` `hang_before_health`, then `migrate_then_crash`. Print that
identity with `shaman __build-identity <path to the target binary>`, run by either override build. These are the faults the spec names for this test seam (#996, Part 4), and #999 implements
them. Have the desktop app and a TUI open on the same Server while it happens.

| # | Check | How | Result |
| --- | --- | --- | --- |
| 1 | The old binaries come back, macOS | `shasum -a 256` of `Contents/MacOS/shaman-desktop` and `Contents/Helpers/shaman` in `/Applications/Shaman.app` matches what was there before the update; where the installed build was signed, `codesign --verify --deep --strict /Applications/Shaman.app` still passes | not yet performed |
| 2 | The old binaries come back, Windows | `Get-FileHash` of `shaman.exe` and `shaman-desktop.exe` matches what was there before the update | not yet performed |
| 3 | The old binaries come back, Linux | `sha256sum` of `shaman` and `shaman-desktop` matches what was there before the update | not yet performed |
| 4 | The database comes back | After `migrate_then_crash`, every Session is listed and opens, and no `shaman.db-wal` or `shaman.db-shm` written by the new version is left | not yet performed |
| 5 | One Client says so, once | Exactly one of the open Clients shows that the update to the new version failed and was rolled back, pointing at `<state_dir>/update.log`; the other shows nothing, and it does not show again after a restart | not yet performed |
| 6 | The failed release is not retried | The Server does not stage the same version again on its own, and a newer release is offered as usual | not yet performed |
