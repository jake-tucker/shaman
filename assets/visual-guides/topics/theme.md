# Theme variables and appearance

Interactive visuals adapt automatically to the reader's theme and light/dark appearance without reloading.

## Runtime appearance and live theme updates
- **Desktop live views**: Before any author script runs, Shaman injects `<style id="shaman-theme-vars">` declaring every `--shaman-*` CSS custom property on `:root`, sets `data-shaman-theme="light"` or `"dark"` on `<html>`, and exposes a frozen `window.shaman` object (`isPreview: false`, getter `appearance` returning `"light"` or `"dark"`, and no-op `ready()`). When the user changes themes while the visual is open, Shaman updates `<style id="shaman-theme-vars">` and `data-shaman-theme` in place and dispatches `CustomEvent('shaman-theme-change', { detail: { appearance } })` on `window` without reloading or losing interaction state.
- **Headless preview (`preview_visual`)**: Emulates `@media (prefers-color-scheme: light|dark)` for each viewport and sets `window.shaman.appearance` (`"light"` or `"dark"`) and `window.shaman.isPreview` (`true`), without injecting desktop's `<style id="shaman-theme-vars">`.
- **Standalone HTML export**: Injects a baseline light/dark set of core `--shaman-*` variables driven by `@media (prefers-color-scheme: dark)` and exposes `window.shaman.appearance` from `matchMedia`.
- **Always provide fallbacks**: Reference variables with clean light defaults and a `@media (prefers-color-scheme: dark)` fallback block (or `var(--shaman-bg, #ffffff)` / `var(--shaman-fg, #0f172a)`) so headless previews, desktop live views, and offline exports all look crisp in both light and dark modes.
- **Canvas, Chart.js, and Three.js theming**: Read resolved values via `getComputedStyle(document.documentElement).getPropertyValue('--shaman-...')` (falling back when empty) and re-read + redraw inside a `shaman-theme-change` listener and a `prefers-color-scheme` `MediaQueryList` listener.

## Documented `--shaman-*` CSS custom properties
All 62 variables populated by Shaman's desktop theme stylesheet:
- **Appearance**: `--shaman-appearance` (`light` or `dark`).
- **Backgrounds**: `--shaman-bg`, `--shaman-bg-subtle`, `--shaman-bg-elevated`, `--shaman-bg-muted`, `--shaman-bg-accent`, `--shaman-bg-inverse`.
- **Foregrounds**: `--shaman-fg`, `--shaman-fg-muted`, `--shaman-fg-subtle`, `--shaman-fg-accent`, `--shaman-fg-inverse`.
- **Borders**: `--shaman-border`, `--shaman-border-subtle`, `--shaman-border-strong`, `--shaman-border-focus`.
- **Semantic colours**:
  - Accent: `--shaman-accent`.
  - Info: `--shaman-info`, `--shaman-info-bg`, `--shaman-info-border`, `--shaman-info-icon`.
  - Success: `--shaman-success`, `--shaman-success-bg`, `--shaman-success-border`, `--shaman-success-icon`.
  - Warning: `--shaman-warning`, `--shaman-warning-bg`, `--shaman-warning-border`, `--shaman-warning-icon`.
  - Danger: `--shaman-danger`, `--shaman-danger-bg`, `--shaman-danger-border`, `--shaman-danger-icon`.
- **Chart palette**: `--shaman-chart-1`, `--shaman-chart-2`, `--shaman-chart-3`, `--shaman-chart-4`, `--shaman-chart-5`, `--shaman-chart-6`, `--shaman-chart-errands`, `--shaman-chart-muted`, `--shaman-chart-grid`.
- **Typography**: `--shaman-font-sans`, `--shaman-font-mono`, `--shaman-text-xs`, `--shaman-text-sm`, `--shaman-text-base`, `--shaman-text-md`, `--shaman-text-lg`, `--shaman-text-xl`, `--shaman-leading-tight`, `--shaman-leading-normal`.
- **Spacing**: `--shaman-space-1` (4px), `--shaman-space-2` (8px), `--shaman-space-3` (12px), `--shaman-space-4` (16px), `--shaman-space-5` (20px), `--shaman-space-6` (24px), `--shaman-space-8` (32px).
- **Radii**: `--shaman-radius-xs`, `--shaman-radius-sm`, `--shaman-radius-md`, `--shaman-radius-lg`, `--shaman-radius-xl`, `--shaman-radius-full`.
