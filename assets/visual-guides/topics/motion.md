# Motion 15.0.3 reference

## Loading and global
- Load as a classic script: `<script src="shaman-lib://motion"></script>` (canonical key `libs/motion/motion.js`).
- Exposes `window.Motion` (vanilla JavaScript API—not React `motion/react`). Do not import as an ES module.

## Core vanilla JS exports on `window.Motion`
- **`Motion.animate(target, keyframes, options)`**: Animates CSS properties, independent transforms (`x`, `y`, `scale`, `rotate`, `skewX`, `skewY`), SVG attributes, plain JS objects, or numeric values (`Motion.animate(0, 100, { onUpdate })`).
- **Sequences**: Pass an ordered array of `[target, keyframes, options]` segments directly to `Motion.animate(sequence, options)` (there is no separate `timeline` export in Motion 15).
- **Controls returned by `animate(...)`**: `play()`, `pause()`, `stop()`, `cancel()`, `complete()`, `speed`, `time`, and `.finished` promise—ideal for wiring Play/Pause, Reset, and scrubber sliders in interactive demonstrations.
- **Timing and springs**: `Motion.spring(...)` (supports `stiffness`, `damping`, `mass`, or `visualDuration` + `bounce`), `Motion.stagger(stepSeconds, { startDelay, from, ease })`, `Motion.cubicBezier(x1, y1, x2, y2)`, `Motion.steps(count, direction)`, `Motion.easeIn`, `Motion.easeOut`, `Motion.easeInOut`, and `Motion.delay(fn, seconds)`.
- **Interaction and scroll observers**: `Motion.hover(target, onStart)`, `Motion.press(target, onStart)`, `Motion.inView(target, onEnter, options)`, `Motion.scroll(callbackOrAnimation, options)`, and `Motion.resize(target, onResize)`.
- **Values and utilities**: `Motion.motionValue(initial)`, `Motion.springValue(source, options)`, `Motion.transform(inputRange, outputRange)`, `Motion.mix(from, to, progress)`, `Motion.clamp(min, max, value)`, `Motion.wrap(min, max, value)`, `Motion.frame`, and `Motion.cancelFrame`.

## Reduced motion, stills, and playback
- Check `window.matchMedia('(prefers-reduced-motion: reduce)').matches`: when true, use instant transitions (`duration: 0`) or jump straight to target states instead of looping animations.
- During `window.shaman?.isPreview`, jump animations to a clear representative timestamp (`controls.time = ...; controls.pause()`) or final settled state and call `window.shaman.ready()`, avoiding blank or opacity-0 stills.
- Prefer animating `transform` and `opacity` for smooth frame pacing, and pause active `Motion.animate` controls when `document.hidden` becomes true.

> Pinned to Motion 15.0.3 (MIT — Copyright (c) 2024 Motion B.V.).
