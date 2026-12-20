# iPhone network map verification checklist (#1304)

Reproducible installed-build verification steps for Spec #1276 Phase 4 (carried into physical iPhone verification #1309).

## 1. Build and install on physical iPhone

Run from the repository root (keeping `SDKROOT` unset for iOS builds):

```sh
scripts/build-ios-core.sh device
cd ios
xcodebuild build -project Shaman.xcodeproj -scheme Shaman -configuration Release \
  -destination 'generic/platform=iOS' -derivedDataPath build/device \
  -allowProvisioningUpdates -allowProvisioningDeviceRegistration -quiet
xcrun devicectl device info lockState --device '<device name>' --json-output -
xcrun devicectl device install app --device '<device name>' \
  build/device/Build/Products/Release-iphoneos/Shaman.app
xcrun devicectl device process launch --device '<device name>' com.jaketucker.shaman
```

For simulator verification with canned scenarios:

```sh
scripts/build-ios-core.sh
cd ios && UDID=$(../scripts/ios-simulator.sh)
xcodebuild build -project Shaman.xcodeproj -scheme Shaman \
  -destination "platform=iOS Simulator,id=$UDID" -derivedDataPath build/xcode -quiet
xcrun simctl install "$UDID" build/xcode/Build/Products/Debug-iphonesimulator/Shaman.app
```

## 2. Two windows, foreground session, and backup release

1. Pair the iPhone with at least two Servers (e.g. `Studio` and `laptop`) with a Relay configured so `Studio` can maintain a validated backup while actively viewed.
2. Open a second window (or split/stage window) and open **Servers & device → Network map** in both windows.
3. Select `Studio` in Window 1 (zoom in and pan) and `laptop` in Window 2 (switch to List). Confirm both share live updates while keeping independent selection, zoom, pan, history, and sheet detent.
4. Open an active session on `Studio` in the foreground: confirm `Studio`'s active connection shows a validated backup when eligible.
5. Leave the session (return to the listing) while both network maps remain open.
6. Confirm `Studio`'s backup is allowed to release without any extra recovery dials, probes, or retained backup carriers, and both maps continue passive inspection.

## 3. Backgrounding, access withdrawal, network switch, and return

1. Pair `Studio` with a second machine `NAS` (mutual connection sharing enabled) so `Studio` reports `NAS` as a report-only machine to the iPhone.
2. Open **Network map** on the iPhone, inspect `NAS`, and verify `NAS` is selected with `Studio` in Back history.
3. Background the app (leave the last foreground map) by switching to another app or the Home Screen.
4. While backgrounded:
   - Withdraw `network:read` (or pause access) for the iPhone on `Studio`.
   - Switch the iPhone from Wi-Fi to cellular (disable Wi-Fi in Control Centre).
5. Return to Shaman:
   - Confirm **Refreshing network** appears immediately, previous local paths and measurements are marked stale, and no old backup reads as ready.
   - Confirm `NAS` is purged immediately from selection and Back history, focus returns cleanly to **This iPhone**, and no stale report-only machine or pre-background detail reply reappears.
   - Repeat with `Studio` (a paired server) selected before backgrounding: confirm `Studio` selection and in-memory zoom/pan are preserved using local evidence while its access shows paused.

Simulator equivalent:

```sh
xcrun simctl launch --terminate-running-process "$UDID" com.jaketucker.shaman \
  --fake authorisedNetwork --servers-and-device
# Open Network map -> List -> tap attic, then post:
xcrun simctl spawn "$UDID" notifyutil -p com.jaketucker.shaman.fake.mapBackgroundReturn
```

## 4. Wi-Fi to cellular, Low Data Mode, and battery / transport comparison

1. Enable **Settings → Cellular → Cellular Data Options → Low Data Mode** (or Wi-Fi **Low Data Mode**).
2. Open **Network map** and confirm the **Low Data Mode** notice appears in the sheet (`Routine measurements reduced; details load on demand`).
3. Confirm optional technical details remain hidden until **Show network details** is explicitly tapped, and release automatically when lowering the sheet or leaving inspection.
4. Trigger a live handoff (e.g. walk off Wi-Fi onto cellular so an active direct QUIC connection promotes to its relay path) or withdraw a server: confirm handoffs and withdrawals appear immediately even in Low Data Mode.
5. Compare transport and battery impact with **Instruments → Network** and **Energy Log** over two 5-minute windows (one with Network map closed, one with Network map open on an idle listing):
   - Confirm no extra dials, probes, backup upgrades, or wakeups occur while the map is open.
   - Confirm backgrounding the app cancels all remote topology SSE streams and drops network activity to zero.

## 5. Real Bonjour interface evidence and local network denial

1. On the same Wi-Fi LAN as a paired Server, open **Network map** and confirm the paired Server appears inside the **Wi-Fi** Bonjour region (no raw `en0` interface name shown by default).
2. Tap the **Wi-Fi** region label and confirm observer (`Observed by this iPhone`), evidence age, and limits (relay coexistence and Tailscale note). Tap **Show network details** in the expanded sheet to verify the receiving interface name (`en0`), then lower the sheet and confirm it clears.
3. Deny local network access in **Settings → Privacy & Security → Local Network → Shaman**.
4. Return to **Network map**: confirm **Local network access denied** banner with **Open Settings** button, Bonjour regions withdrawn, and independently known relay connections preserved without automatic prompts or forced checks.

## 6. Accessibility, Dynamic Type, Reduce Motion, crowded layouts, and gestures

1. **VoiceOver focus after removal:** Enable VoiceOver, select a report-only machine (or paired server), remove/revoke it, and confirm VoiceOver announces return to **This iPhone** and moves focus to the sheet heading without trapping focus or leaving stale Back entries.
2. **Dynamic Type:** Set **Settings → Accessibility → Display & Text Size → Larger Text** to Accessibility Extra Extra Extra Large (AX3/AX5). Open **Network map**, verify the collapsed, half-height, and expanded sheet headers and controls remain legible without clipping, and navigate the equivalent **List** view.
3. **Reduce Motion:** Enable **Settings → Accessibility → Motion → Reduce Motion**. Trigger a handoff (`Direct → Relay`) and confirm transitions snap cleanly without motion while keeping the selected connection and sheet position stable.
4. **Crowded layouts & gestures:** Launch `--fake crowdedNetworkMap --servers-and-device` (8 paired servers, 6 report-only machines, 2 Bonjour groups). Verify nodes do not collide, pinch-to-zoom does not fight panning or drag the bottom sheet, sheet drag indicator raises/lowers smoothly above the graph, and **Centre on this iPhone** recovers from any pan/zoom state.
