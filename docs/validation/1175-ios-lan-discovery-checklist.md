# Issue #1175: iOS Foreground Bonjour Discovery — Physical Permission & Energy Checklist

Prepared for [issue #1175](https://github.com/jake-tucker/shaman/issues/1175) (part of [Spec #1168](https://github.com/jake-tucker/shaman/issues/1168) · Phase 1 · Addressing and LAN discovery, ADR-0120, and decision [#1069](https://github.com/jake-tucker/shaman/issues/1069#issuecomment-7706603871)) to feed into the human physical release hold [issue #1179](https://github.com/jake-tucker/shaman/issues/1179).

> **Public-safe evidence rule:** Record anonymous observations only. Never include real discovery secrets, pairing tokens, identity keys, private IP addresses, hostnames, Wi-Fi SSIDs, MAC addresses, or account identifiers in logs, screenshots, or reports.

## 1. Preconditions & built bundle verification

Run on an installed **Release** build (`scripts/build-ios-core.sh device` + Release archive) on a physical iPhone (iOS 27.1+) after the coordinated Phase 1 cutover ([#1177](https://github.com/jake-tucker/shaman/issues/1177)) enables LAN discovery, paired with at least one Serving Server on macOS, Linux, or Windows:

- [ ] Built `Shaman.app/Info.plist` declares `NSBonjourServices = ["_shaman._tcp"]` and no unrelated service types.
- [ ] Built `Shaman.app/Info.plist` carries `NSLocalNetworkUsageDescription` stating accurately that Shaman finds and reaches paired machines on the local network (ordinary English capitalization; never implies an unpaired nearby device picker).
- [ ] No unpaired-device picker exists anywhere in the app UI.

## 2. Local network permission matrix

| # | Scenario | Steps | Expected behaviour |
| ---: | --- | --- | --- |
| 1 | Unpaired cold launch | Install fresh build with zero paired servers; launch to pairing screen. | **Zero** Local Network permission prompt; zero Bonjour browsing (`NWBrowser` stays stopped). |
| 2 | First prompt — **Allow** | Pair with a server, then move the server to a new LAN IP (no relay). Bring Shaman to the front. | OS Local Network prompt shows accurate usage copy. Tapping **Allow** rediscovers the server on the LAN without re-pairing. |
| 3 | Confirmed denial — initial or Settings toggle OFF | Deny the Local Network prompt (or switch off **Settings → Privacy & Security → Local Network → Shaman** while paired). | Affected Bonjour browsing and in-flight resolutions stop immediately with **no retry loop** (confirm zero repeated mDNS query bursts in Console / packet capture). Unreachable local-only remote surfaces **Open Settings**; a remote reachable via relay or non-local direct way keeps working normally. |
| 4 | Permission recovery after returning from Settings | From the denied state, tap **Open Settings**, enable Local Network for Shaman, and return to Shaman without force-quitting. | Genuine return from background resets permission state, restarts the single shared `NWBrowser`, clears the Settings remedy, and rediscovers the paired server on the LAN. |

## 3. Multi-window, background, wake, VPN & confinement checks

- [ ] **Two foreground windows (where supported):** Open two app windows; confirm one shared `NWBrowser` runs. Background one window while the other remains active and confirm browsing stays active without restarting.
- [ ] **Last background transition:** Send the last foreground window to the background (switch to another app or Home screen). Confirm Bonjour browsing stops immediately and any in-flight `DNSServiceResolve` / `DNSServiceGetAddrInfo` cancels cleanly, with **zero** background mDNS packets emitted.
- [ ] **System overlay alone:** Pull down Control Center or Notification Center and dismiss without backgrounding Shaman. Confirm active discovery is not torn down or restarted.
- [ ] **Same-address sleep/wake:** Lock the iPhone for ≥ 30 s while remaining on the same Wi-Fi network and IP address, unlock, and return to Shaman. Confirm stale memory-only LAN candidates are invalidated, `browse_generation` advances, and fresh rediscovery succeeds.
- [ ] **VPN toggle while satisfied:** Connect and disconnect a VPN profile while Wi-Fi remains satisfied. Confirm the browser restarts with a fresh generation, off-link / VPN-routed / proxy-intercepted addresses are rejected, and on-link LAN rediscovery resumes once the VPN disconnects.
- [ ] **Unmatched noise isolation:** Advertise unrelated `_shaman._tcp` services (wrong secret / synthetic noise) on the same LAN. Confirm in packet capture / Console that Shaman sends **zero** `DNSServiceResolve` or `DNSServiceGetAddrInfo` queries for unmatched instances.
- [ ] **Memory-only persistence check:** Inspect the app container's `remotes.json` after successful LAN rediscovery; confirm the ephemeral discovered LAN IP is **not** written to `remotes.json` (only authenticated updates persist automatic ways).

## 4. Latency, traffic & energy validation (Spec #1168 provisional budgets)

Run with Xcode Instruments (**Energy Log** + **Network**) on a physical iPhone on Wi-Fi, comparing a baseline build (discovery disabled) against the Phase 1 build (discovery active) in identical settled-viewing conditions:

- [ ] **LAN rediscovery latency (20 trials):** Change the paired server's LAN IP (with relay disabled) and measure time from route availability / foreground return to first useful authenticated output. Record **p50**, **p95**, and **worst** against the **< 3 s p95** provisional budget.
- [ ] **Settled-viewing energy (≥ 1 hour on Wi-Fi):** Leave a paired iPhone viewing a settled session in the foreground for at least 60 minutes (with periodic unrelated LAN Bonjour chatter present). Record total energy impact, radio wakeups, and mDNS byte/packet counts against targets:
  - Relative extra energy: **≤ 5%** vs baseline.
  - Extra traffic per connection: **≤ 100 KiB/h**.
- [ ] **Background & Low Data Mode cost:** Verify **0 bytes** of Bonjour discovery traffic while backgrounded (after last window leaves the front). Verify Low Data Mode suppresses speculative upgrades while keeping necessary foreground recovery functional.

## 5. Anonymous physical observation log (for #1179)

Record results under `#1179` before ratifying Phase 1 release:

| Field | Value |
| --- | --- |
| Device model & iOS version | _e.g., iPhone 18 Pro · iOS 27.2_ |
| Build revision & archive profile | _commit SHA · Release_ |
| `Info.plist` check (`_shaman._tcp` & copy) | _PASS / FAIL_ |
| Permission matrix (scenarios 1–4) | _PASS / FAIL + notes_ |
| Multi-window, background, overlay, wake, VPN, noise isolation | _PASS / FAIL + notes_ |
| Rediscovery latency (20 trials: p50 / p95 / worst) | _ms / ms / ms_ |
| 1-hour Wi-Fi energy delta & extra KiB/h | _% · KiB/h · radio wakeups_ |
| Background mDNS traffic | _0 bytes / notes_ |
| Maintainer sign-off | _name · date_ |
