# iPhone network map review

Throwaway browser prototype for [Prototype the iPhone network map and review handoffs on a small screen](https://github.com/jake-tucker/shaman/issues/1275). All data, ages and actions are fixtures. No requests leave the page. The phone frame is 390 × 778 CSS pixels at full width. Controls outside it drive the simulation.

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

## Captures

| Comparison | Screens |
| --- | --- |
| Start and replay | [Phone](phone.png) · [Studio](direct.png) · [Handoff](handoff.png) · [Replacement](replacement.png) |
| Alternate inspectors | [Timeline](timeline.png) · [Compare](compare.png) |
| Density | [26 machines, panned and zoomed out](crowded.png) · [Large-text list](list.png) |
| Evidence | [Field](field.png) · [Withdrawal](withdraw.png) · [Coverage and denial](coverage.png) · [Wake](wake.png) |

## Limits

Fixed positions expose collisions and shrinking labels at low zoom. The list provides a separate way to inspect the same evidence. Entry buttons simulate the destinations. The sheet, Settings, larger text and motion controls approximate iOS. The browser accessibility tree and simulated touch input cannot establish actual VoiceOver reading order, focus after removal, Dynamic Type layout, native sheet detents or gesture conflicts. Repeat these on device. Transport neutrality, permissions, background expiry and multiwindow behaviour need separate implementation checks.
