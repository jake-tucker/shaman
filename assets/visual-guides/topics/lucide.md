# Lucide 1.93.0 reference

## Loading and global
- Load as a classic script: `<script src="shaman-lib://lucide"></script>` (canonical key `libs/lucide/lucide.min.js`).
- Exposes `window.lucide` containing `createIcons`, `createElement`, `icons`, and every PascalCase icon definition (such as `lucide.Play`, `lucide.Pause`, `lucide.RotateCcw`, `lucide.ZoomIn`, `lucide.ZoomOut`, `lucide.Check`, `lucide.AlertTriangle`). Do not import as an ES module.

## Core API surface
- **Declarative replacement**: Place `<i data-lucide="play"></i>` (or any placeholder element with kebab-case `data-lucide="<icon-name>"`) in HTML and call `lucide.createIcons()` after the DOM is ready.
  - Optional options object: `lucide.createIcons({ icons, nameAttr, attrs, root })`. In the bundled UMD build, `icons` defaults to `lucide.icons`, `nameAttr` defaults to `"data-lucide"`, and `root` defaults to `document`.
  - Pass `attrs` (for example `{ 'stroke-width': 1.75, width: 16, height: 16 }`) to style replaced SVGs consistently, or set `width`, `height`, `stroke-width`, or `class` directly on the placeholder element.
- **Programmatic SVG creation**: Call `lucide.createElement(lucide.Pause, { width: 16, height: 16, 'stroke-width': 1.75 })` to obtain an `<svg>` DOM node directly when updating dynamic controls (such as swapping Play and Pause icons without rescanning the whole document).

## Styling and accessibility
- Lucide SVGs render with `stroke="currentColor"` and `fill="none"`, so they inherit CSS `color` automatically—pair them with `--shaman-fg`, `--shaman-fg-muted`, or semantic `--shaman-info-icon` / `--shaman-success-icon` / `--shaman-warning-icon` / `--shaman-danger-icon` variables.
- When an icon sits inside a button that already has visible text or an `aria-label`, `lucide.createIcons()` automatically sets `aria-hidden="true"` on the SVG. For standalone meaningful icons without adjacent text, supply `aria-label` (or a visually hidden label) on the button or element.
- Verify icon names via `preview_visual` console diagnostics: unknown `data-lucide` names log a console warning and leave the placeholder empty.

> Pinned to Lucide 1.93.0 (ISC — Copyright (c) 2026 Lucide Icons and Contributors; Feather-derived icons MIT — Copyright (c) 2013-present Cole Bemis).
