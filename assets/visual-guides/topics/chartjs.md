# Chart.js 4.6.3 reference

## Loading and global
- Load as a classic script: `<script src="shaman-lib://chart.js"></script>` (canonical key `libs/chart.js/chart.umd.min.js`).
- Exposes `window.Chart` with every built-in controller, element, scale, and plugin pre-registered (`Chart.umd` bundle). Do not import as an ES module.

## Core API surface
- **Constructor**: `new Chart(canvasOrContext, { type, data, options, plugins })`. Call `chart.update()` after mutating `chart.data` or `chart.options`, and `chart.destroy()` before recreating a chart on the same `<canvas>`.
- **Built-in chart types (`type`)**: `bar` (horizontal via `options.indexAxis: 'y'`), `line`, `scatter`, `bubble`, `pie`, `doughnut`, `radar`, `polarArea`, plus mixed charts by setting `type` per dataset.
- **Built-in scales (`options.scales.<id>.type`)**: `category`, `linear`, `logarithmic`, `radialLinear`, `time`, and `timeseries`. Note that `time`/`timeseries` scales require a date adapter—prefer pre-formatted category labels or numeric `linear` scales with tick formatters since no external date adapter is bundled.
- **Built-in plugins (`options.plugins`)**: `legend`, `tooltip`, `title`, `subtitle`, `filler`, `decimation`, `colors`.

## Responsive sizing in Shaman
- Wrap every `<canvas>` in a `position: relative` container with an explicit pixel height (for example `height: 320px`) or CSS `aspect-ratio` + `max-height`, and set `options.responsive: true` and `options.maintainAspectRatio: false` when controlling height via the wrapper.
- Never size chart containers with `vh` or viewport-height units (rejected by `preview_visual`).

## Theme integration and contrast
- Read `--shaman-chart-1` through `--shaman-chart-6`, `--shaman-chart-muted`, `--shaman-chart-grid`, `--shaman-fg`, `--shaman-fg-muted`, and `--shaman-bg-elevated` from `getComputedStyle(document.documentElement)` (with light/dark fallbacks).
- Apply resolved colours to dataset `borderColor`/`backgroundColor`, scale `ticks.color`, `grid.color`, `title.color`, `legend.labels.color`, and tooltip styling.
- Listen for `shaman-theme-change` (and `prefers-color-scheme`) to refresh colour properties and call `chart.update('none')` without losing interactive state (such as hidden series toggles).

## Preview stills and reduced motion
- During `preview_visual`, Shaman automatically suppresses Chart.js entrance animations so stills capture full final bars, lines, and arcs immediately.
- For live views, check `matchMedia('(prefers-reduced-motion: reduce)').matches` and set `options.animation: false` when reduced motion is preferred.
- Prefer clear axis titles, units in tick/tooltip callbacks, and readable font sizes (`>= 11px`) so labels stay legible at narrow widths, adjusting freely when a cleaner annotation communicates better.

> Pinned to Chart.js 4.6.3 (MIT — Copyright (c) 2014-2024 Chart.js Contributors).
