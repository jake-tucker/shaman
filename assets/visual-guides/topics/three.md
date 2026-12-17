# Three.js 0.187.0 reference

## Loading as ES modules
- Three.js is bundled strictly as ES modules (never load via a classic `<script src>`):
  - Core module: `'shaman-lib://three'` or `'./libs/three/three.module.js'` (automatically resolves its companion `'libs/three/three.core.js'`).
  - OrbitControls addon: `'shaman-lib://three/addons/controls/OrbitControls.js'` or `'./libs/three/addons/controls/OrbitControls.js'` (automatically resolves `'libs/three/three.module.js'` and `'libs/three/three.core.js'`).
- When importing `OrbitControls.js`, declare a `<script type="importmap">` mapping `"three"` to `"./libs/three/three.module.js"` (or `"shaman-lib://three"`) so the addon's bare `"three"` import resolves cleanly in preview, live desktop display, and standalone export.

## Mandatory headless WebGL fallback
- Sandboxed headless previews run with `--disable-gpu`, so WebGL context creation may fail in `preview_visual` even when the user's desktop supports WebGL.
- Always guard `new THREE.WebGLRenderer(...)` inside `try / catch` (and check whether a WebGL context can be created):
  - If WebGL succeeds, render the 3D scene normally.
  - If WebGL is unavailable, render a clear, informative fallback (such as a 2D `<canvas>` orthographic/isometric projection of the same geometry, or an annotated SVG/HTML diagram) and note briefly that interactive 3D requires WebGL. Never leave a blank black box or throw an uncaught exception.

## Core scene and camera conventions
- Typical setup: `THREE.Scene`, `THREE.PerspectiveCamera` (or `THREE.OrthographicCamera`), `THREE.WebGLRenderer({ canvas, antialias: true, alpha: true, preserveDrawingBuffer: true })`, geometry + PBR/standard/basic materials, hemisphere/directional lighting, and `OrbitControls(camera, renderer.domElement)`.
- Setting `preserveDrawingBuffer: true` helps reliable live viewport PNG capture on desktop when readers copy or save a snapshot.
- Size the stage container with an explicit CSS pixel height (or `aspect-ratio` + pixel `max-height`, never `vh`), set `renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2))`, and observe the container with `ResizeObserver` to update `camera.aspect`, `camera.updateProjectionMatrix()`, and `renderer.setSize(width, height, false)`.

## Controls, stills, reduced motion, and theming
- Enable smooth `controls.enableDamping = true` and expose explicit Reset Camera / Preset View buttons so readers are never trapped by wheel zoom inside the transcript.
- **Preview stills & reduced motion**: When `window.shaman?.isPreview` is true (or `prefers-reduced-motion: reduce` is active), render one well-framed initial frame synchronously without an infinite auto-spin loop, then call `window.shaman.ready()`.
- **Theme sync**: Read `--shaman-bg`, `--shaman-fg`, `--shaman-chart-1..6`, and `--shaman-border` from `getComputedStyle(document.documentElement)` to tint scene backgrounds, grids, and annotations, and update on `shaman-theme-change`.
- Avoid unbundled external textures, HDRIs, or GLTF fetches—generate procedural textures/geometries locally or use captured local images (`assets/...`).

> Pinned to Three.js 0.187.0 (MIT — Copyright (c) 2010-2026 three.js authors).
