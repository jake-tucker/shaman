# KaTeX 0.19.1 reference

## Loading stylesheet, fonts, and scripts
- **Required stylesheet**: Always include `<link rel="stylesheet" href="libs/katex/katex.min.css">` (or `shaman-lib://katex/katex.min.css`). Including this stylesheet automatically binds all 20 bundled `KaTeX_*.woff2` math fonts offline for preview, live display, and standalone HTML export.
- **Classic script mode**:
  - Core: `<script src="shaman-lib://katex"></script>` (`libs/katex/katex.min.js`) -> global `window.katex`.
  - Auto-render extension (optional): `<script src="libs/katex/contrib/auto-render.min.js"></script>` (load after `katex.min.js`) -> global `window.renderMathInElement`.
- **ES module mode** (inside `<script type="module">`):
  - Core: `import katex from 'libs/katex/katex.mjs'` (also exports named `render`, `renderToString`, `version`).
  - Auto-render: `import renderMathInElement from 'libs/katex/contrib/auto-render.mjs'` (auto-resolves `libs/katex/katex.mjs`).

## Core API surface
- **`katex.render(texString, element, options)`**: Renders a LaTeX expression directly into a DOM container.
- **`katex.renderToString(texString, options)`**: Returns an HTML string for inserting into templates or labels.
- **`renderMathInElement(rootElement, options)`**: Scans a DOM subtree and renders math delimited by `delimiters` (defaults include `$$...$$`, `\(...\)`, `\[...\]`, and `\begin{equation}...\end{equation}`; pass explicit `delimiters` if you also want single `$...$`).
- **Useful options**:
  - `displayMode: true` for centered block equations, `false` for inline equations.
  - `throwOnError: false` to keep rendering remaining equations while highlighting a malformed expression (`errorColor`), or `true` during authoring so `preview_visual` catches syntax typos as exceptions.
  - `strict: 'warn'` (or `false`) and `macros: { '\\R': '\\mathbb{R}' }` for reusable notation.

## Layout, theming, and preview readiness
- KaTeX inherits CSS `color` and `font-size`, so set text colour via `--shaman-fg` (with light/dark fallback) and wrap wide display equations in `overflow-x: auto; max-width: 100%` containers so long formulas never cause page-wide horizontal overflow on narrow screens.
- After rendering equations, wait for `document.fonts.ready` before calling `window.shaman?.ready()` so every bundled `KaTeX_*.woff2` glyph is painted in the preview still.

> Pinned to KaTeX 0.19.1 (MIT — Copyright (c) 2013-2020 Khan Academy and other contributors).
