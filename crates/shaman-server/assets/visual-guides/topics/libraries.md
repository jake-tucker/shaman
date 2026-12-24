# Bundled offline visual libraries

Shaman bundles six pinned, integrity-verified client-side libraries with the server so interactive visuals work completely offline with zero CDN or network access.

## Addressing and loading bundled libraries
- Reference a bundled library using either the shorthand `shaman-lib://<id>` (or `shaman-lib://<id>/<asset>`) or canonical relative paths `libs/<id>/<asset>` (rewritten to `libs/...` at preview time).
- Load each asset using the HTML element that matches its kind—mismatched kinds are rejected before the browser launches:
  - **Classic scripts**: `<script src="shaman-lib://<id>"></script>` or `<script src="libs/<id>/<file>"></script>` (sets a `window.*` global).
  - **ES modules**: `<script type="module">` importing from `'shaman-lib://<id>'` or `'./libs/<id>/<file>'`, or mapped via `<script type="importmap">`.
  - **Stylesheets**: `<link rel="stylesheet" href="libs/<id>/<file>">` (or CSS `@import`).
- **On-demand resolution**: Shaman resolves and binds ONLY the libraries and assets your document explicitly requests (plus declared companion modules/fonts and licence notices for offline export).
- **Budget & immutability**: Bundled library assets do not count against the 25 MiB authored document allowance. Published visuals bind exact content hashes so future Shaman library upgrades never alter historical visuals.
- Unknown library names, path traversals, or unapproved external URLs are rejected cleanly with no network fallback.

## Bundled catalog and focused reference topics
Read the dedicated topic below before authoring with a library:
- `chartjs` — **Chart.js 4.6.3** (MIT): classic script `shaman-lib://chart.js` (`libs/chart.js/chart.umd.min.js`), global `window.Chart`. Best for standard 2D statistical charts (bar, line, scatter, bubble, pie, doughnut, radar, polarArea).
- `motion` — **Motion 15.0.3** (MIT): classic script `shaman-lib://motion` (`libs/motion/motion.js`), global `window.Motion`. Best for spring physics, DOM/SVG keyframe sequences, staggers, and interactive gesture motion.
- `d3` — **D3 7.9.2** (ISC): classic script `shaman-lib://d3` (`libs/d3/d3.min.js`), global `window.d3`. Best for custom data-driven SVG/Canvas visualizations, force graphs, hierarchies, treemaps, scales, and zoom/brush exploration.
- `lucide` — **Lucide 1.93.0** (ISC / MIT): classic script `shaman-lib://lucide` (`libs/lucide/lucide.min.js`), global `window.lucide`. Best for crisp vector UI icons in controls, status badges, and mockups.
- `three` — **Three.js 0.187.0** (MIT): ES module `shaman-lib://three` (`libs/three/three.module.js`, auto-resolves `libs/three/three.core.js`) plus `libs/three/addons/controls/OrbitControls.js`. Best for interactive 3D scenes and geometry (must include a non-WebGL fallback for headless preview).
- `katex` — **KaTeX 0.19.1** (MIT): stylesheet `libs/katex/katex.min.css` (auto-binds all 20 WOFF2 fonts) plus classic scripts `shaman-lib://katex` (`libs/katex/katex.min.js`), `libs/katex/contrib/auto-render.min.js`, or ES modules `libs/katex/katex.mjs`, `libs/katex/contrib/auto-render.mjs`. Best for fast typeset mathematics and equations.
