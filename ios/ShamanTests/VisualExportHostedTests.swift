import CoreGraphics
import ShamanCore
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import ShamanUI

@MainActor
private func waitUntilExport(
  timeout: Duration = .seconds(10),
  pollInterval: Duration = .milliseconds(30),
  _ condition: () -> Bool
) async throws -> Bool {
  let deadline = ContinuousClock.now + timeout
  while ContinuousClock.now < deadline {
    if condition() { return true }
    try await Task.sleep(for: pollInterval)
  }
  return condition()
}

@MainActor
private func waitUntilExportAsync(
  timeout: Duration = .seconds(10),
  pollInterval: Duration = .milliseconds(40),
  _ condition: () async throws -> Bool
) async throws -> Bool {
  let deadline = ContinuousClock.now + timeout
  while ContinuousClock.now < deadline {
    if try await condition() { return true }
    try await Task.sleep(for: pollInterval)
  }
  return try await condition()
}

private struct RGBA {
  let r: Int
  let g: Int
  let b: Int
  let a: Int
}

private struct DecodedBitmap {
  let width: Int
  let height: Int
  let bytes: [UInt8]

  init?(pngData: Data) {
    guard let image = UIImage(data: pngData), let cgImage = image.cgImage else { return nil }
    let width = cgImage.width
    let height = cgImage.height
    guard width > 0, height > 0 else { return nil }
    var buffer = [UInt8](repeating: 0, count: width * height * 4)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGBitmapInfo.byteOrder32Big.rawValue | CGImageAlphaInfo.premultipliedLast.rawValue
    guard
      let context = CGContext(
        data: &buffer,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: width * 4,
        space: colorSpace,
        bitmapInfo: bitmapInfo)
    else { return nil }
    context.draw(cgImage, in: CGRect(x: 0, y: 0, width: width, height: height))
    self.width = width
    self.height = height
    self.bytes = buffer
  }

  /// Samples the mean RGB across a small interior patch centered at normalized coordinates `(nx, ny)` in `[0, 1]`.
  func samplePatch(nx: Double, ny: Double, radius: Int = 4) -> RGBA {
    let cx = min(max(Int((Double(width) * nx).rounded()), 0), width - 1)
    let cy = min(max(Int((Double(height) * ny).rounded()), 0), height - 1)
    var rSum = 0
    var gSum = 0
    var bSum = 0
    var aSum = 0
    var count = 0
    for y in max(0, cy - radius)...min(height - 1, cy + radius) {
      for x in max(0, cx - radius)...min(width - 1, cx + radius) {
        let idx = (y * width + x) * 4
        rSum += Int(bytes[idx])
        gSum += Int(bytes[idx + 1])
        bSum += Int(bytes[idx + 2])
        aSum += Int(bytes[idx + 3])
        count += 1
      }
    }
    return RGBA(r: rSum / count, g: gSum / count, b: bSum / count, a: aSum / count)
  }

  func containsVividMagentaChrome() -> Bool {
    var idx = 0
    while idx + 3 < bytes.count {
      let r = Int(bytes[idx])
      let g = Int(bytes[idx + 1])
      let b = Int(bytes[idx + 2])
      if r > 240 && g < 15 && b > 240 {
        return true
      }
      idx += 4
    }
    return false
  }
}

/// 4-quadrant interactive visual exercising DOM/filter, SVG, 2D Canvas, and WebGL live PNG snapshot capture
/// (mirroring desktop macOS `#1239` `verify_wkwebview_live_capture_on_main_thread`).
private let fourQuadrantVisualHTML = """
  <!doctype html>
  <html lang="en">
  <head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <style>
      * { box-sizing: border-box; margin: 0; padding: 0; }
      html, body { width: 100%; height: 100%; overflow: hidden; background: #101010; }
      .grid {
        display: grid;
        grid-template-columns: 50% 50%;
        grid-template-rows: 50% 50%;
        width: 100vw;
        height: 100vh;
      }
      #dom-quad { background: rgb(30, 80, 200); position: relative; }
      #dom-quad.mutated { background: rgb(30, 168, 70); }
      #apply-filter {
        position: absolute;
        left: 2px;
        top: 2px;
        width: 4px;
        height: 4px;
        opacity: 0.01;
        border: 0;
      }
      #svg-quad svg, #canvas-2d, #canvas-gl { width: 100%; height: 100%; display: block; }
    </style>
  </head>
  <body>
    <div class="grid">
      <div id="dom-quad"><button id="apply-filter" type="button">Filter</button></div>
      <div id="svg-quad">
        <svg viewBox="0 0 100 100" preserveAspectRatio="none">
          <rect id="svg-rect" x="0" y="0" width="100" height="100" fill="rgb(30, 150, 180)"></rect>
        </svg>
      </div>
      <canvas id="canvas-2d" width="160" height="120"></canvas>
      <canvas id="canvas-gl" width="160" height="120"></canvas>
    </div>
    <script>
      window.__bootCount = (window.__bootCount || 0) + 1;
      window.__mutated = false;

      const ctx2d = document.getElementById('canvas-2d').getContext('2d');
      function draw2D(mutated) {
        ctx2d.fillStyle = mutated ? 'rgb(240, 130, 30)' : 'rgb(220, 70, 50)';
        ctx2d.fillRect(0, 0, 160, 120);
      }

      const glCanvas = document.getElementById('canvas-gl');
      const gl = glCanvas.getContext('webgl', { preserveDrawingBuffer: true })
        || glCanvas.getContext('experimental-webgl', { preserveDrawingBuffer: true });
      window.__webglActive = Boolean(gl);
      function drawGL(mutated) {
        if (!gl) return;
        if (mutated) {
          gl.clearColor(0.62, 0.16, 0.80, 1.0);
        } else {
          gl.clearColor(0.15, 0.25, 0.65, 1.0);
        }
        gl.clear(gl.COLOR_BUFFER_BIT);
        gl.finish();
      }

      function renderAll(mutated) {
        const domQuad = document.getElementById('dom-quad');
        domQuad.classList.toggle('mutated', mutated);
        document.getElementById('svg-rect').setAttribute(
          'fill',
          mutated ? 'rgb(230, 200, 32)' : 'rgb(30, 150, 180)');
        draw2D(mutated);
        drawGL(mutated);
      }

      document.getElementById('apply-filter').addEventListener('click', () => {
        window.__mutated = true;
        renderAll(true);
      });

      renderAll(false);
      window.__ready = true;
    </script>
  </body>
  </html>
  """

@MainActor
private final class HostedVisualExportWindow {
  let window: UIWindow
  let rootView: UIView
  let container: VisualWebViewContainerView

  init(windowSize: CGSize = CGSize(width: 360, height: 360), visualSize: CGSize = CGSize(width: 320, height: 240))
    throws
  {
    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    window.frame = CGRect(origin: .zero, size: windowSize)
    window.windowLevel = .alert + 1

    let controller = UIViewController()
    // Vivid magenta surrounding chrome proves live snapshot excludes parent app chrome.
    controller.view.backgroundColor = UIColor(red: 1, green: 0, blue: 1, alpha: 1)

    let container = VisualWebViewContainerView(
      frame: CGRect(
        x: (windowSize.width - visualSize.width) / 2,
        y: (windowSize.height - visualSize.height) / 2,
        width: visualSize.width,
        height: visualSize.height))
    controller.view.addSubview(container)

    window.rootViewController = controller
    window.makeKeyAndVisible()
    window.layoutIfNeeded()

    self.window = window
    self.rootView = controller.view
    self.container = container
  }

  func tearDown() {
    container.host?.detach(from: container)
    container.host = nil
    window.isHidden = true
    window.rootViewController = nil
  }
}

@MainActor
private final class OfflineNavigationObserver: NSObject, WKNavigationDelegate {
  var finished = false
  var failed: (any Error)?

  func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
    finished = true
  }

  func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: any Error) {
    failed = error
  }

  func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: any Error)
  {
    failed = error
  }
}

@Suite("Real WKWebView live PNG snapshot capture and offline standalone HTML export", .serialized, .oneWindowAtATime)
@MainActor
struct VisualExportHostedTests {
  @Test func mountedVisualRequiresVisibleAreaInsideBothScrollViewAndWindow() async throws {
    let hosted = try HostedVisualExportWindow()
    defer { hosted.tearDown() }

    let scroll = UIScrollView(frame: CGRect(x: 20, y: 20, width: 160, height: 100))
    scroll.contentInsetAdjustmentBehavior = .never
    scroll.contentSize = CGSize(width: 160, height: 300)
    hosted.rootView.addSubview(scroll)
    hosted.container.frame = scroll.bounds
    scroll.addSubview(hosted.container)

    let bundle = VisualDocumentBundle(html: Data("<p>Visible</p>".utf8), assets: [])
    let host = IsolatedVisualHost(bundle: bundle) { _ in }
    defer { host.tearDown() }
    hosted.container.host = host
    host.attach(to: hosted.container)
    let ready = try await waitUntilExport { host.isCaptureReady }
    try #require(ready)
    let webView = try #require(host.webView)
    var readiness: [Bool] = []
    host.onCaptureReadinessChange = { [weak host] in readiness.append(host?.isCaptureReady == true) }

    // The web view still overlaps the window, but its last row has left the scroll viewport.
    scroll.contentOffset.y = scroll.bounds.height
    #expect(webView.window === hosted.window)
    #expect(!webView.isHidden)
    #expect(webView.convert(webView.bounds, to: hosted.window).intersects(hosted.window.bounds))
    #expect(!host.isCaptureReady)
    await #expect(throws: VisualSnapshotError.notVisible) {
      _ = try await host.captureLivePNG()
    }

    scroll.contentOffset.y -= 1
    #expect(host.isCaptureReady)
    #expect(readiness == [false, true])

    scroll.frame.origin.y = hosted.window.bounds.maxY + scroll.bounds.height
    #expect(!host.isCaptureReady)
    await #expect(throws: VisualSnapshotError.notVisible) {
      _ = try await host.captureLivePNG()
    }
  }

  @Test func livePNGCaptureCapturesMutatedDOMSVG2DCanvasAndWebGLWithoutChromeOrReloadAndRefusesHidden() async throws {
    let hosted = try HostedVisualExportWindow()
    defer { hosted.tearDown() }

    let bundle = VisualDocumentBundle(html: Data(fourQuadrantVisualHTML.utf8), assets: [])
    let host = IsolatedVisualHost(bundle: bundle) { _ in }
    defer { host.tearDown() }

    hosted.container.host = host
    host.attach(to: hosted.container)

    let ready = try await waitUntilExportAsync {
      guard host.state == .ready, host.isCaptureReady else { return false }
      let flag = try? await host.evaluateJavaScript("window.__ready === true") as? Bool
      return flag == true
    }
    #expect(ready, "4-quadrant interactive visual should finish loading and become capture-ready")

    // Wait two animation frames so initial DOM, SVG, 2D Canvas, and WebGL pixels are composited.
    _ = try await host.evaluateJavaScript(
      "window.__rafTick = 0; requestAnimationFrame(() => requestAnimationFrame(() => { window.__rafTick = 1; })); true")
    let initialPainted = try await waitUntilExportAsync {
      (try? await host.evaluateJavaScript("window.__rafTick === 1") as? Bool) == true
    }
    #expect(initialPainted)

    let webglActive = (try? await host.evaluateJavaScript("window.__webglActive === true") as? Bool) ?? false
    #expect(webglActive, "WKWebView on iOS simulator should provide a WebGL context for live snapshot verification")

    // 1. Capture initial viewport PNG.
    let initialPNG = try await host.captureLivePNG()
    #expect(VisualSnapshotValidation.isValidPNG(initialPNG))
    let initialBitmap = try #require(DecodedBitmap(pngData: initialPNG))
    #expect(!initialBitmap.containsVividMagentaChrome(), "snapshot must exclude surrounding Shaman app chrome")

    let initDOM = initialBitmap.samplePatch(nx: 0.25, ny: 0.25)
    let initSVG = initialBitmap.samplePatch(nx: 0.75, ny: 0.25)
    let init2D = initialBitmap.samplePatch(nx: 0.25, ny: 0.75)
    let initGL = initialBitmap.samplePatch(nx: 0.75, ny: 0.75)

    // Initial expected colors: DOM blue (30,80,200), SVG teal (30,150,180), 2D coral (220,70,50).
    #expect(initDOM.b > initDOM.g + 60 && initDOM.b > 150, "initial DOM quadrant should be blue, got \(initDOM)")
    #expect(initSVG.g > 110 && initSVG.b > 130 && initSVG.r < 90, "initial SVG quadrant should be teal, got \(initSVG)")
    #expect(init2D.r > 170 && init2D.g < 110 && init2D.b < 90, "initial 2D canvas should be coral, got \(init2D)")
    if webglActive {
      #expect(initGL.b > initGL.r + 60 && initGL.b > 120, "initial WebGL quadrant should be blue-purple, got \(initGL)")
    }

    // 2. Mutate interactive filter state (DOM + SVG + 2D Canvas + WebGL) without reloading.
    _ = try await host.evaluateJavaScript(
      """
      document.getElementById('apply-filter').click();
      window.__rafTick = 0;
      requestAnimationFrame(() => requestAnimationFrame(() => { window.__rafTick = 2; }));
      true
      """)
    let mutatedPainted = try await waitUntilExportAsync {
      (try? await host.evaluateJavaScript("window.__rafTick === 2") as? Bool) == true
    }
    #expect(mutatedPainted)

    let mutatedPNG = try await host.captureLivePNG()
    #expect(VisualSnapshotValidation.isValidPNG(mutatedPNG))
    #expect(mutatedPNG != initialPNG, "live PNG snapshot must reflect interactive DOM/SVG/Canvas/WebGL mutations")

    let bootCount = (try? await host.evaluateJavaScript("window.__bootCount") as? Int) ?? -1
    #expect(bootCount == 1, "live capture must not reload or replay document JavaScript")

    let mutatedBitmap = try #require(DecodedBitmap(pngData: mutatedPNG))
    #expect(!mutatedBitmap.containsVividMagentaChrome(), "mutated snapshot must exclude surrounding app chrome")

    let mutDOM = mutatedBitmap.samplePatch(nx: 0.25, ny: 0.25)
    let mutSVG = mutatedBitmap.samplePatch(nx: 0.75, ny: 0.25)
    let mut2D = mutatedBitmap.samplePatch(nx: 0.25, ny: 0.75)
    let mutGL = mutatedBitmap.samplePatch(nx: 0.75, ny: 0.75)

    // Mutated expected colors: DOM green (30,168,70), SVG gold (230,200,32), 2D orange (240,130,30), WebGL violet (158,41,204).
    #expect(mutDOM.g > mutDOM.b + 50 && mutDOM.g > 130, "mutated DOM quadrant should be green, got \(mutDOM)")
    #expect(mutSVG.r > 180 && mutSVG.g > 160 && mutSVG.b < 90, "mutated SVG quadrant should be gold, got \(mutSVG)")
    #expect(mut2D.r > 190 && mut2D.g > 95 && mut2D.b < 80, "mutated 2D canvas should be orange, got \(mut2D)")
    if webglActive {
      #expect(
        mutGL.r > initGL.r + 60 && mutGL.b > 150 && mutGL.g < 90,
        "mutated WebGL quadrant should shift to magenta-violet (webglActive=\(webglActive)), init=\(initGL), mut=\(mutGL)"
      )
    }

    // 3. Hidden container refuses capture cleanly without returning stale bytes.
    hosted.container.isHidden = true
    #expect(!host.isCaptureReady)
    await #expect(throws: VisualSnapshotError.notVisible) {
      _ = try await host.captureLivePNG()
    }
    hosted.container.isHidden = false
    #expect(host.isCaptureReady)

    // 4. Detached from window refuses capture cleanly.
    hosted.container.removeFromSuperview()
    #expect(!host.isCaptureReady)
    await #expect(throws: VisualSnapshotError.notVisible) {
      _ = try await host.captureLivePNG()
    }

    // 5. Torn-down host refuses capture cleanly.
    host.tearDown()
    #expect(!host.isCaptureReady)
    await #expect(throws: VisualSnapshotError.notReady) {
      _ = try await host.captureLivePNG()
    }
  }

  @Test func standaloneExportHTMLOpensOfflineInOriginalAuthoredStateWithoutCredentialsOrInteractionState() async throws
  {
    let preview = FakeConversation.placedVisualPreview
    let exportPayload = FakeConversation.fakeVisualStandaloneHTML(
      visualID: FakeConversation.placedVisualID,
      title: preview.title,
      accent: .systemBlue)
    let htmlString = try #require(String(data: Data(exportPayload.bytes), encoding: .utf8))

    // Verify standalone HTML contains zero Shaman credentials, session IDs, or mutated interaction state.
    #expect(htmlString.contains("Content-Security-Policy"))
    #expect(htmlString.contains("sandbox=\"allow-scripts\""))
    #expect(htmlString.contains("data:image/png;base64,"))
    #expect(!htmlString.contains("Authorization"))
    #expect(!htmlString.contains("Bearer "))
    #expect(!htmlString.contains("shaman-visual://"))
    #expect(!htmlString.contains("Count: 1"))

    // Write as a temporary `.html` file (just like VisualPreparedShare) and load offline in a real WKWebView.
    let sharePayload = try #require(VisualExporter.htmlPayload(for: preview, payload: exportPayload))
    let prepared = try VisualPreparedShare.writeTemporaryFile(for: sharePayload)
    defer { prepared.cleanup() }
    #expect(prepared.fileURL.lastPathComponent == preview.htmlFilename)

    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    window.frame = CGRect(x: 0, y: 0, width: 360, height: 480)
    window.windowLevel = .alert + 1
    let controller = UIViewController()
    window.rootViewController = controller
    window.makeKeyAndVisible()
    defer {
      window.isHidden = true
      window.rootViewController = nil
    }

    let config = WKWebViewConfiguration()
    config.websiteDataStore = .nonPersistent()
    config.defaultWebpagePreferences.allowsContentJavaScript = true

    // Block every network URL (http/https/ws/wss) so this proves pure offline rendering.
    let offlineRuleJSON = """
      [
        {
          "trigger": { "url-filter": "^https?://" },
          "action": { "type": "block" }
        },
        {
          "trigger": { "url-filter": "^wss?://" },
          "action": { "type": "block" }
        }
      ]
      """
    let ruleList: WKContentRuleList? = try await withCheckedThrowingContinuation { continuation in
      WKContentRuleListStore.default().compileContentRuleList(
        forIdentifier: "shaman-offline-export-test-v1",
        encodedContentRuleList: offlineRuleJSON
      ) { list, error in
        if let error {
          continuation.resume(throwing: error)
        } else {
          continuation.resume(returning: list)
        }
      }
    }
    if let ruleList {
      config.userContentController.add(ruleList)
    }

    let webView = WKWebView(frame: controller.view.bounds, configuration: config)
    let observer = OfflineNavigationObserver()
    webView.navigationDelegate = observer
    controller.view.addSubview(webView)
    webView.loadFileURL(prepared.fileURL, allowingReadAccessTo: prepared.directoryURL)

    let loaded = try await waitUntilExport { observer.finished || observer.failed != nil }
    #expect(loaded)
    #expect(observer.failed == nil)

    // Verify sandboxed iframe rendered offline with title & original authored state (`Count: 0`, `Selected region: All`).
    let iframeSandbox =
      try await webView.evaluateJavaScript(
        "document.querySelector('iframe')?.getAttribute('sandbox') || ''") as? String
    #expect(iframeSandbox == "allow-scripts")

    let srcdoc =
      try await webView.evaluateJavaScript(
        "document.querySelector('iframe')?.getAttribute('srcdoc') || ''") as? String
    #expect(srcdoc?.contains("Count: 0") == true)
    #expect(srcdoc?.contains("Selected region: <strong id=\"selected-region\">All</strong>") == true)
    #expect(srcdoc?.contains("data:image/png;base64,") == true)
    #expect(srcdoc?.contains("Count: 2") == false)
  }
}
