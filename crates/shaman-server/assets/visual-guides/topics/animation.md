# Animation, reduced motion, stills, and playback

Motion should clarify causality, state transitions, or algorithms—not decorate static numbers. Every animated visual also produces a captured still preview for terminals, static display mode, and initial transcript layout.

## Purposeful motion and reduced motion
- Animate properties that explain change (position along a path, sorting swaps, state highlights, interpolation between scenarios) and keep durations crisp.
- Honour `@media (prefers-reduced-motion: reduce)` in CSS and `window.matchMedia('(prefers-reduced-motion: reduce)').matches` in JavaScript: disable autoplay loops, replace sweeping entrances with immediate state changes, and let the reader step manually through states.
- Prefer GPU-friendly properties (`transform`, `opacity`) over layout-thrashing properties (`top`, `left`, `width`, `height`) for smooth frame pacing.

## Designing meaningful stills and preview readiness
- Make the initial render show a rich, legible, representative state—never start at `opacity: 0`, an empty canvas, or an unpopulated pre-entrance frame.
- Inspect `window.shaman.isPreview` (`true` during headless `preview_visual` capture; `false` in live views and standalone exports) to jump straight to a representative mid-action or settled frame during preview capture while keeping full interactivity and motion live.
- Call `window.shaman.ready()` once asynchronous layout, font loading, canvas drawing, or initial simulation ticks have produced the intended still frame:
  - When a script references `shaman.ready`, preview capture waits for `shaman.ready()` up to a 3-second readiness deadline per viewport before capturing.
  - Without `shaman.ready()`, preview capture detects readiness automatically after load, media/font settling, and layout quiescence.
- **Continuous animations**: If a page runs a continuous `requestAnimationFrame` loop without calling `shaman.ready()`, Shaman detects the loop and settles after a bounded ~350 ms window to capture a mid-motion frame instead of timing out. Calling `shaman.ready()` after drawing an intentional still gives deterministic results faster.
- **Chart.js entrance animations**: During `preview_visual`, Shaman automatically suppresses Chart.js entrance animations (`Chart.defaults.animation = false` and constructor wrapping) so charts capture at full final geometry rather than half-grown bars.

## Playback controls for demonstrations
- For simulations, step-by-step algorithms, timelines, or physics scenes, provide clear controls:
  - Play / Pause toggle button with explicit state label or icon + `aria-pressed`.
  - Step backward / Step forward buttons or a timeline scrubber slider displaying the current step/time.
  - Reset button returning cleanly to the starting state.
  - Optional speed selector (for example 0.5x, 1x, 2x) when pacing matters.
- Pause continuous loops automatically when `document.hidden` becomes true or when reduced motion is active, and resume cleanly when the reader presses Play.
