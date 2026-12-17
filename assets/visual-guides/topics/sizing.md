# Sizing, viewports, and avoiding resize feedback loops

Shaman reserves a published visual's measured dimensions in the transcript before loading its live view so scrolling never jumps. Clean, content-driven sizing is essential.

## Viewport bounds and display contexts
- **Default desktop transcript width**: `760` CSS pixels (used when `preview_visual` is called without `viewport_width` or `viewports`).
- **Allowed preview viewport width range**: `240` to `1,600` CSS pixels. Check at least a narrow width (for example `360`–`420` px) alongside desktop (`760` px) when layout reflows significantly.
- **Inline transcript height**: Inline visuals fit to roughly one viewport in height and scroll internally beyond that. Keep primary dashboards, charts, and comparisons compact (typically `320`–`720` px tall) so the reader sees the whole visual without internal scrolling.
- **Expanded viewer**: Readers can expand any visual to fill the window and collapse back without losing state. Use fluid widths (`width: 100%`, sensible `max-width` if desired) and `ResizeObserver` for canvases/SVGs so expanding reveals extra breathing room cleanly.
- **Screenshot height cap**: Preview capture is capped at `4,000` CSS pixels tall; taller documents set `truncated: true` in diagnostics.

## Forbidden viewport-height units and dynamic feedback loops
- Because Shaman measures a document's intrinsic content height to size its frame, heights expressed relative to the viewport create unbounded resize feedback loops.
- `preview_visual` statically rejects all ten viewport-height CSS units in stylesheets and inline styles: `vh`, `dvh`, `svh`, `lvh`, `vb`, `dvb`, `svb`, `lvb`, `vmin`, and `vmax`.
- `preview_visual` also runs a dynamic resize probe (growing the measurement viewport from 600 px to 900 px) and rejects documents whose content height grows proportionally with viewport height (for example scripts sizing containers from `window.innerHeight`).
- **What to use instead**:
  - Let normal document flow determine height (`height: auto`, natural content blocks).
  - Give `<canvas>` wrappers, Three.js stages, and D3 containers an explicit CSS pixel height (such as `320px` or `420px`) or a CSS `aspect-ratio` combined with `width: 100%` and `max-height` in pixels.
  - Size responsive SVG diagrams via `viewBox` plus `width: 100%; height: auto` (or fixed pixel height) rather than `window.innerHeight`.

## Preventing horizontal overflow
- Set `box-sizing: border-box` globally, avoid fixed pixel widths wider than the narrowest target viewport, and wrap flex/grid tracks (`grid-template-columns: repeat(auto-fit, minmax(..., 1fr))` with `min-width: 0` on grid/flex children).
- Check `horizontal_overflow` in `preview_visual` diagnostics across every tested viewport and resolve any unintended overflow before publishing.
