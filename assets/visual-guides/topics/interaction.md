# Interaction, controls, and input ownership

Interactive visuals run inside Shaman's transcript inline and in an expanded viewer, and can also be exported as standalone HTML files. Design controls so they feel effortless in all three contexts.

## Focus and scroll ownership
- **Immediate pointer actions**: Clicks, hover tooltips, button presses, range sliders, and drag interactions work immediately on inline visuals without requiring an extra activation click.
- **Transcript scroll stays first**: While an inline visual is unfocused, mouse wheel and trackpad scrolling continue scrolling the transcript rather than getting trapped by internal scroll panes or zoomable canvases.
- **Deliberate focus**: Once a reader focuses an inline visual (or opens the expanded viewer, which takes input immediately), wheel and keyboard events route to the page. Pressing `Escape` returns focus to the transcript—avoid swallowing `Escape` unless dismissing an open in-page popover or dialog first.
- **Avoid accidental zoom traps**: For zoomable charts, D3 canvases, or Three.js `OrbitControls`, provide visible `+` / `-` / `Reset` controls alongside wheel zoom, and keep the initial view well-framed without requiring scrolling.

## Light, purposeful controls
- Keep controls compact, self-explanatory, and directly tied to what the reader wants to compare or inspect (filters, series toggles, parameter sliders, scenario tabs, search/highlight, or playback buttons).
- Group controls in a wrapping flex bar so they remain usable at narrow widths without clipping or horizontal overflow.
- Show the active parameter values and units next to sliders and toggles so the visual remains readable even in a still screenshot.

## Keyboard and screen-reader accessibility
- Use native semantic HTML controls (`<button>`, `<input>`, `<select>`, `<label>`, `<fieldset>`, `role="tablist"`) so keyboard navigation, focus rings, and assistive technologies work out of the box.
- Provide visible `:focus-visible` outlines (for example using `--shaman-border-focus`) and accessible names (`aria-label` or visible labels) on icon-only buttons.
- Announce dynamic readouts or step changes concisely with `aria-live="polite"` where helpful, without spamming live regions on every animation frame.

## Ephemeral, independent state
- Interaction state is intentionally local to each live window instance: Shaman never persists or synchronises JavaScript state across windows, devices, restarts, or offscreen eviction.
- Moving between the inline view and the expanded viewer reuses the same live instance on desktop, preserving filters, tabs, and camera state—use responsive CSS and `ResizeObserver` so resizing does not wipe state.
- Clicking **Restart** in Shaman reloads the published initial state, so ensure the initial render is immediately useful and clean.
- Do not rely on `localStorage`, `sessionStorage`, `indexedDB`, or cookies—they are unavailable inside the opaque sandboxed origin.
