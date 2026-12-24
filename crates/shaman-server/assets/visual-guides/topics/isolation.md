# Isolation, sandbox, and Content Security Policy

Shaman treats every authored HTML visual as untrusted—in headless preview, live desktop display, replay, across paired machines, and in standalone export.

## What is allowed inside a visual
- Inline `<script>` (classic and `type="module"`), inline `<style>`, DOM manipulation, SVG, 2D Canvas, WebGL (where supported by the host), CSS and JS animations, local computation, and interactive controls.
- Explicitly requested bundled server libraries served offline under `libs/<id>/...` (or via `shaman-lib://<id>`).
- Permitted local PNG, JPEG, GIF, and WebP images captured at preview time and served under `assets/<hash>.<ext>`, plus inline `data:` and `blob:` URLs for images, fonts, and media.

## What is denied
- **No network access**: Every `http:`, `https:`, WebSocket, WebRTC, CDN script, remote stylesheet, remote font, or external image request is blocked (`connect-src 'none'`, offline DNS/proxy denial in preview). Never reference external CDNs.
- **No filesystem or host access**: Arbitrary local file paths, local scripts/stylesheets, Shaman APIs, session credentials, and Broker calls are unavailable inside the page.
- **Opaque sandbox origin (`sandbox allow-scripts`)**: Cookies, `localStorage`, `sessionStorage`, `IndexedDB`, popups, top-level navigation, `<base>` overrides, frames, workers, plugins/objects, and form submissions are denied (`default-src 'none'`, `frame-src 'none'`, `child-src 'none'`, `worker-src 'none'`, `object-src 'none'`, `base-uri 'none'`, `form-action 'none'`).
- **No raw HTML in Markdown**: Raw HTML written directly in a Markdown message is never executed; interactive HTML must go through `preview_visual` and `publish_visual`.

## The `window.shaman` runtime surface
- Shaman exposes a single frozen, unprivileged object on `window.shaman` with three members and nothing else:
  - `window.shaman.isPreview`: `true` during headless `preview_visual` capture, `false` in live views and standalone exports.
  - `window.shaman.appearance`: `"light"` or `"dark"` (live getter reflecting theme changes on desktop and `prefers-color-scheme` in standalone exports).
  - `window.shaman.ready()`: signals preview capture that a meaningful frame is ready (no-op in live views and standalone exports).
- Check `window.shaman?.isPreview` defensively so a page also runs cleanly if opened directly without the helper.

## Fail-closed display and standalone export
- On clients or hosts where live isolated embedding cannot be enforced (or when a reader chooses static display mode), Shaman displays the stored still preview and plain-text description rather than weakening isolation.
- Exported standalone HTML files wrap the authored page in a restrictive CSP and `<iframe sandbox="allow-scripts" referrerpolicy="no-referrer" srcdoc="...">` with zero host credentials, session IDs, or machine paths (external browser protections are best-effort).
