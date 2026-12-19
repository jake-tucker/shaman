# iPhone network map review

Throwaway SwiftUI prototype for [Prototype the iPhone network map and review handoffs on a small screen](https://github.com/jake-tucker/shaman/issues/1275).

## Native iPhone review

From the root of the `prototype/iphone-network-map` checkout on a Mac with the project's iOS simulator tools, run

```sh
scripts/ios-prototype-network-map.sh A --focus Studio
```

The script builds the debug app over the fake core and launches it on the checkout's iPhone 18 Pro in Device Hub. Omit `--focus Studio` to start at [Servers & device](native/device.png). Tap Network map for [this iPhone](native/phone.png), or Details under Studio and then Show on network map to inspect Studio. Closing the map returns to the entry screen.

Use the black bar in the half or expanded sheet. The arrows cycle through A (connections), B (timeline) and C (comparison). Start, Handoff and Replace change the same pair of machines. Drag the sheet or tap its chevrons. Tap a path, a machine or a related machine. The top buttons switch to the list, go back through selections and centre on this phone. Pinch or use the zoom buttons. Tap the reporting count for coverage.

### Local discovery

Start at [this iPhone](native/phone.png). The fixture gives the phone Wi-Fi and a USB Ethernet adapter. It sees Studio and homelab on Wi-Fi, scratch and laptop on Ethernet. Each tinted region groups current Bonjour matches on one receiving interface. Tap **Found on Wi-Fi** or **Found on Ethernet** in the graph or list to inspect the source and age. A group establishes neither a physical LAN nor the path in use.

Select Studio A and tap [Handoff](native/handoff.png). The fixture keeps receiving Wi-Fi announcements while A switches to the West relay. Compare that with turning off **Bonjour matches** in the sheet menu. The regions disappear while the independently observed connections and selection remain. Try [denial](native/denied.png) and [wake](native/wake.png) too. The group names describe the receiving interfaces and cannot be renamed in this prototype.

The sheet's ellipsis menu controls the fixtures, including Crowded, Large text, Reduce motion, Find Field, Withdraw Studio report, Deny local network, Wake and Fresh reports. These simulate changes inside the map. The fake core's server details remain at the initial snapshot. No connectivity check, setting or permission changes a real network.

| Native captures | iPhone 18 Pro |
| --- | --- |
| Connection cards | [Start](native/studio.png) · [Handoff](native/handoff.png) · [Replacement](native/replacement.png) |
| Replacement alternatives | [Timeline](native/timeline.png) · [Compare](native/compare.png) |
| Inspection | [Field](native/field.png) · [Wake](native/wake.png) · [Local network denied](native/denied.png) · [Grouped list](native/list.png) · [Large-text list](native/large.png) |

For example, launch directly into the other scenes with

```sh
scripts/ios-prototype-network-map.sh B --focus Studio --step Replace
scripts/ios-prototype-network-map.sh C --focus Studio --step Handoff --denied
scripts/ios-prototype-network-map.sh A --focus Field --expanded --crowded
scripts/ios-prototype-network-map.sh A --focus Studio --list --big --wake
```

A simulator walkthrough exercised both entries, graph and card selection, replay, layouts, list, sheet controls, report withdrawal, Back, centring and coverage. Test VoiceOver, two-finger zoom, sheet dragging and Reduce Motion by hand. Graph text scales with zoom. Use the list and inspector for Dynamic Type. The fixtures cannot verify real background expiry, sharing permissions or transport behaviour.

## Earlier browser comparison

All data, ages and actions are fixtures. No requests leave the page. The phone frame is 390 × 778 CSS pixels at full width. Controls outside it drive the simulation.

On branch `prototype/iphone-network-map`, double-click [index.html](index.html) locally. On macOS run from the repository root with

```sh
open ios/prototype-network-map/index.html
```

Use the bottom arrows or left and right keys to compare `?variant=A` (connections), `?variant=B` (timeline) and `?variant=C` (comparison). Reset all restores the Studio starting scene in the current layout. Only the layout is in the URL.

## Review prompts

1. Start in Studio details. Read A, then choose Handoff and Replace in order. After each step, which connections are live, which path carries each, and what could take over? What stayed selected? Repeat in List with Reduce motion.
2. Enter from Servers & device. Pan, pinch or use the zoom buttons. Pick Studio, use the sheet arrows or drag the handle, then follow a related machine. Try Back and Centre on this iPhone. Repeat with Crowded and Large text. Where do you lose your place?
3. Find Field and expand. Who observed the path? What can you infer about the relay? Withdraw while inspecting Field. Try Back. Repeat after navigating away from Field before withdrawal.
4. Reset, choose Handoff, deny LAN, then open the reporting count. What is still working? Try Wake and Fresh report. Which observations are current at each step?

## Browser captures

| Comparison | Screens |
| --- | --- |
| Start and replay | [Phone](phone.png) · [Studio](direct.png) · [Handoff](handoff.png) · [Replacement](replacement.png) |
| Alternate inspectors | [Timeline](timeline.png) · [Compare](compare.png) |
| Density | [26 machines, panned and zoomed out](crowded.png) · [Large-text list](list.png) |
| Evidence | [Field](field.png) · [Withdrawal](withdraw.png) · [Coverage and denial](coverage.png) · [Wake](wake.png) |

## Browser limits

Fixed positions expose collisions and shrinking labels at low zoom. The list provides a separate way to inspect the same evidence. Entry buttons simulate the destinations. The sheet, Settings, larger text and motion controls approximate iOS. The browser accessibility tree and simulated touch input cannot establish actual VoiceOver reading order, focus after removal, Dynamic Type layout, native sheet detents or gesture conflicts. Repeat these on device. Transport neutrality, permissions, background expiry and multiwindow behaviour need separate implementation checks.
