# Preview workflow and diagnostics (`preview_visual`)

Always render and inspect an interactive HTML visual privately with `preview_visual` before publishing it. Unpublished previews stay private to your session and are discarded automatically when your turn settles.

## Inputs and size limits
- Pass **exactly one** of:
  - `html`: self-contained inline UTF-8 HTML string, up to **512 KiB**.
  - `file_path`: absolute path to a `.html` or `.htm` file on the owning server inside the session's permitted scope, up to **2 MiB**. If the session's file scope cannot be established, pass inline `html` instead.
- **Local image capture**: Permitted local PNG, JPEG, GIF, and WebP images within the session's scope (up to **10 MiB** each, up to 256 image references) are captured into content-addressed memory blobs at preview time so later edits or deletions never break the visual.
- **Total document budget**: Up to **25 MiB** for the complete authored document plus captured images. Bundled server libraries (`libs/...` / `shaman-lib://...`) are tracked outside this 25 MiB allowance.
- Arbitrary local file dependencies (non-image files, local scripts/styles) and unapproved external scripts or styles are rejected before the browser launches.

## Viewports and appearances
- Calling `preview_visual` with neither `viewport_width` nor `viewports` renders one default desktop transcript viewport: **760 CSS px**, `light` appearance.
- For a single viewport, pass `viewport_width` (`240`–`1,600` CSS px) and/or `appearance` (`"light"` or `"dark"`).
- For responsive and theme checks in one call, pass `viewports` (1 to **6** entries, each with `width`, optional `appearance`, and optional `label`; cannot be combined with `viewport_width`).
- The **first included viewport** supplies the stored still preview when you publish that `preview_id`, so place your primary desktop view first.

## Readiness, timeouts, and concurrency
- Overall execution timeout: **20 seconds** per `preview_visual` call.
- Readiness deadline: up to **3 seconds** per viewport, bounded by the shared 20-second execution budget across all requested viewports in a multi-viewport call. Pages referencing `shaman.ready` wait for `window.shaman.ready()` up to that deadline; otherwise readiness settles automatically (continuous `requestAnimationFrame` loops settle after ~350 ms).
- Server concurrency cap: **2** concurrent previews per server.
- If `visuals.previewBrowser` is set to `automatic` and the managed preview browser is not yet installed, the first call downloads and verifies it automatically while keeping the call pending; do not poll. If the preview browser is unavailable (offline, `manual` without installation, or sandbox prerequisites missing), fall back to Mermaid or ordinary Markdown.

## Inspecting screenshots and diagnostics
- Each successful call returns one session-scoped `preview_id`, structured diagnostics per viewport, and labelled PNG image blocks.
- Check every viewport for:
  - `content_width`, `content_height`, `captured_height`, and `truncated` (`true` when content exceeds the **4,000 px** capture height cap).
  - `horizontal_overflow` (resolve unintended clipping or overflow).
  - `console` entries, `exceptions`, `missing_resources`, and `blocked_resources`.
  - `readiness.kind` (`automatic`, `explicit_ready` when triggered by `shaman.ready()`, `continuous_animation`, or `deadline` timeout) and `chart_animation_suppressed`.
  - Payload limits: screenshots exceeding provider payload bounds are explicitly flagged as omitted in labels and diagnostics rather than silently truncated—reduce viewport count or height and re-preview if an important screenshot was omitted.
- Revise privately with fresh `preview_visual` calls until the screenshots and diagnostics are clean; publish only your chosen `preview_id`.
