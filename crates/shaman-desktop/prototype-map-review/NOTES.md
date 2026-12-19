# Network map in Rune

Throwaway comparison for [Prototype desktop network maps and compare how people read a handoff](https://github.com/jake-tucker/shaman/issues/1246). The fixtures are fictional. Debug scenes run in a separate window without starting or contacting a Shaman server.

From the branch root, open either renderer with one command.

```sh
cargo run --locked -p shaman-desktop -- --scene prototype-map-canvas
```

Use the buttons at the bottom or the left and right arrow keys to switch. Both renderers use [one set of fixtures, replay and inspector](../src/prototype_map.rs). Each keeps its own zoom and pan. The graph refits when the available area changes. Select a device or connection label in Canvas, or a card or wire in NodeGraph. Use Fit to get back to the overview.

1. Watch Studio A during Replay. At four seconds, it moves onto its validated relay path. B stays direct and the reverse pairing stays idle. At eight seconds, A returns to direct with a revalidated backup. Compare Forge, where F closes and G opens.
2. Try Missing evidence at the start. Mac knows one backup exists across A and B. Neither gets a standby route drawn.
3. Inspect Field for the Tailscale distinction, Loft for local discovery and an unknown relay leg, and Pocket for paused access.
4. Switch to Crowded to see where labels and routes compete for space. Positions are fixed for this comparison. Automatic layout and handling arbitrary networks remain open.

## Captures

Open [the comparison page](index.html) locally after checkout. It switches between GPU snapshots. Use the native scene above for interaction.

| Scene | NodeGraph | Canvas |
| --- | --- | --- |
| Direct | [Dark](nodes-dark.png) · [Light](nodes-light.png) | [Dark](canvas-dark.png) · [Light](canvas-light.png) |
| Relay handoff | [Dark](nodes-relay-dark.png) · [Light](nodes-relay-light.png) | [Dark](canvas-relay-dark.png) · [Light](canvas-relay-light.png) |
| Crowded | [Dark](nodes-crowded-dark.png) · [Light](nodes-crowded-light.png) | [Dark](canvas-crowded-dark.png) · [Light](canvas-crowded-light.png) |

The scenes are named `prototype-map-nodes` and `prototype-map-canvas`, each also available with `-relay` or `-crowded`. Captures use `--size 1120x780 --scale 1 --settle --theme dark` or `--theme light` and `--snap <path>`.

NodeGraph supplies port placement, wire picking and built-in midpoint labels. The arrows sit in those labels. Solid strokes leave the backup dependent on its label and colour. Canvas draws the arrowheads and dashed backup separately, with the selected connection highlighted across both relay legs. Its clickable labels provide a smaller target than the whole wire. Both views get dense at 26 devices.
