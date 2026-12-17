import ShamanCore
import SwiftUI
import Testing
import UIKit
import WebKit

@testable import ShamanUI

@MainActor
private func waitUntil(
  timeout: Duration = .seconds(8),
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
private func waitUntilAsync(
  timeout: Duration = .seconds(8),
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

private func makeTestPNG(width: Int = 96, height: Int = 48) -> Data {
  let format = UIGraphicsImageRendererFormat()
  format.scale = 1
  let renderer = UIGraphicsImageRenderer(size: CGSize(width: width, height: height), format: format)
  return renderer.pngData { context in
    UIColor.systemBlue.setFill()
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
  }
}

@MainActor
private func allSubviews(in root: UIView) -> [UIView] {
  var result: [UIView] = [root]
  for child in root.subviews {
    result.append(contentsOf: allSubviews(in: child))
  }
  return result
}

@MainActor
private final class HostedInteractiveWindow {
  let window: UIWindow
  let controller: UIHostingController<AnyView>

  init<V: View>(
    size: CGSize = CGSize(width: 340, height: 680),
    style: UIUserInterfaceStyle = .light,
    horizontalSizeClass: UIUserInterfaceSizeClass = .compact,
    verticalSizeClass: UIUserInterfaceSizeClass = .regular,
    @ViewBuilder content: () -> V
  ) throws {
    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    window.frame = CGRect(origin: .zero, size: size)
    window.overrideUserInterfaceStyle = style
    window.traitOverrides.horizontalSizeClass = horizontalSizeClass
    window.traitOverrides.verticalSizeClass = verticalSizeClass
    let controller = UIHostingController(rootView: AnyView(content()))
    window.rootViewController = controller
    window.windowLevel = .alert + 1
    window.makeKeyAndVisible()
    self.window = window
    self.controller = controller
  }

  func resize(
    to size: CGSize,
    horizontalSizeClass: UIUserInterfaceSizeClass,
    verticalSizeClass: UIUserInterfaceSizeClass
  ) {
    window.frame = CGRect(origin: .zero, size: size)
    window.traitOverrides.horizontalSizeClass = horizontalSizeClass
    window.traitOverrides.verticalSizeClass = verticalSizeClass
    window.layoutIfNeeded()
    controller.view.layoutIfNeeded()
  }

  func tearDown() {
    window.isHidden = true
    window.rootViewController = nil
  }
}

private struct SameInstanceHarness: View {
  let preview: VisualPreview
  let stillStore: VisualStillStore
  let liveStore: VisualLiveStore
  let viewer: VisualViewerCoordinator
  let bundle: VisualDocumentBundle
  var sessionKey: String = "s-same"

  var body: some View {
    ZStack {
      ScrollView {
        VisualPreviewCard(
          preview: preview,
          originID: "origin-same",
          stillStore: stillStore,
          sessionKey: sessionKey,
          bundleFetcher: { _ in bundle }
        )
        .padding(12)
        .frame(width: 340)
      }
      if let presented = viewer.presented {
        VisualViewerScreen(presentation: presented) {
          viewer.dismiss()
        }
      }
    }
    .environment(\.visualViewer, viewer)
    .environment(\.visualLiveStore, liveStore)
  }
}

@Suite("Real WKWebView isolated visual hosting", .serialized, .oneWindowAtATime)
@MainActor
struct VisualInteractiveHostedTests {
  @Test("Real WKWebView enforces network/navigation/popup/storage isolation and serves captured assets")
  func realWebViewEnforcesIsolationAndServesCapturedAssets() async throws {
    let badgePNG = makeTestPNG(width: 96, height: 48)
    let probeHTML = """
      <!doctype html>
      <html>
      <body>
        <img id="captured" src="assets/badge.png">
        <img id="missing" src="assets/not-captured.png">
        <a id="ext-link" href="https://example.com/escape">escape</a>
        <input id="file-input" type="file">
        <label id="file-label" for="file-input">Upload</label>
        <script>
          window.__probe = {
            fetchBlocked: false,
            xhrBlocked: false,
            wsBlocked: false,
            webrtcBlocked: false,
            mediaDevicesBlocked: typeof navigator.mediaDevices === 'undefined',
            sendBeaconBlocked: typeof navigator.sendBeacon === 'undefined',
            filePickerApiBlocked: typeof window.showOpenFilePicker === 'undefined',
            fileShowPickerBlocked: false,
            iframeWebrtcBlocked: false,
            popupBlocked: false,
            storageBlocked: false,
            messageHandlersCount: (window.webkit && window.webkit.messageHandlers)
              ? Object.keys(window.webkit.messageHandlers).length : 0,
            shamanFrozen: Object.isFrozen(window.shaman),
            shamanKeys: window.shaman ? Object.keys(window.shaman).sort().join(',') : '',
            shamanIsPreview: window.shaman ? window.shaman.isPreview : null,
            shamanAppearance: window.shaman ? window.shaman.appearance : null,
            done: false
          };

          try {
            const Ctor = window.RTCPeerConnection || window.webkitRTCPeerConnection;
            if (typeof Ctor === 'undefined') {
              window.__probe.webrtcBlocked = true;
            } else {
              const pc = new Ctor({ iceServers: [{ urls: 'stun:127.0.0.1:19302' }] });
              pc.close();
              window.__probe.webrtcBlocked = false;
            }
          } catch (_) {
            window.__probe.webrtcBlocked = true;
          }

          try {
            const iframe = document.createElement('iframe');
            iframe.src = 'about:blank';
            document.body.appendChild(iframe);
            const subCtor = iframe.contentWindow && (iframe.contentWindow.RTCPeerConnection || iframe.contentWindow.webkitRTCPeerConnection);
            window.__probe.iframeWebrtcBlocked = (typeof subCtor === 'undefined' || subCtor === null);
          } catch (_) {
            window.__probe.iframeWebrtcBlocked = true;
          }

          try {
            const input = document.getElementById('file-input');
            if (typeof input.showPicker === 'function') {
              input.showPicker();
              window.__probe.fileShowPickerBlocked = false;
            } else {
              window.__probe.fileShowPickerBlocked = true;
            }
          } catch (_) {
            window.__probe.fileShowPickerBlocked = true;
          }

          try {
            const w = window.open('https://example.com/popup');
            window.__probe.popupBlocked = (w === null || typeof w === 'undefined');
          } catch (_) {
            window.__probe.popupBlocked = true;
          }

          try {
            localStorage.setItem('shaman-test', '1');
            window.__probe.storageBlocked = false;
          } catch (_) {
            window.__probe.storageBlocked = true;
          }

          const wsPromise = new Promise((resolve) => {
            try {
              const ws = new WebSocket('wss://example.com/socket');
              ws.onerror = () => { window.__probe.wsBlocked = true; resolve(); };
              ws.onclose = () => { window.__probe.wsBlocked = true; resolve(); };
              ws.onopen = () => { window.__probe.wsBlocked = false; ws.close(); resolve(); };
            } catch (_) {
              window.__probe.wsBlocked = true;
              resolve();
            }
          });

          const xhrPromise = new Promise((resolve) => {
            try {
              const xhr = new XMLHttpRequest();
              xhr.open('GET', 'https://example.com/xhr');
              xhr.onerror = () => { window.__probe.xhrBlocked = true; resolve(); };
              xhr.onload = () => { window.__probe.xhrBlocked = false; resolve(); };
              xhr.send();
            } catch (_) {
              window.__probe.xhrBlocked = true;
              resolve();
            }
          });

          const fetchPromise = fetch('https://example.com/fetch')
            .then(() => { window.__probe.fetchBlocked = false; })
            .catch(() => { window.__probe.fetchBlocked = true; });

          Promise.all([wsPromise, xhrPromise, fetchPromise]).finally(() => {
            window.__probe.done = true;
          });
        </script>
      </body>
      </html>
      """
    let bundle = VisualDocumentBundle(
      html: Data(probeHTML.utf8),
      assets: [
        VisualCapturedAsset(
          key: "assets/badge.png",
          contentHash: "h-badge",
          mimeType: "image/png",
          bytes: badgePNG)
      ])

    var hostState: IsolatedVisualHost.State = .loading
    let host = IsolatedVisualHost(bundle: bundle, traitCollection: UITraitCollection(userInterfaceStyle: .light)) {
      hostState = $0
    }
    defer { host.tearDown() }

    let hosted = try HostedInteractiveWindow(size: CGSize(width: 340, height: 480), style: .light) {
      VisualWebViewRepresentable(host: host, scrollInteractive: false)
        .frame(width: 340, height: 400)
    }
    defer { hosted.tearDown() }

    #expect(try await waitUntil { hostState == .ready }, "isolated WKWebView should finish loading")

    let probeDone = try await waitUntilAsync {
      (try await host.evaluateJavaScript("Boolean(window.__probe && window.__probe.done)") as? Bool) == true
    }
    #expect(probeDone, "isolation probes should complete")

    let fetchBlocked = try await host.evaluateJavaScript("window.__probe.fetchBlocked") as? Bool
    let xhrBlocked = try await host.evaluateJavaScript("window.__probe.xhrBlocked") as? Bool
    let wsBlocked = try await host.evaluateJavaScript("window.__probe.wsBlocked") as? Bool
    let webrtcBlocked = try await host.evaluateJavaScript("window.__probe.webrtcBlocked") as? Bool
    let iframeWebrtcBlocked = try await host.evaluateJavaScript("window.__probe.iframeWebrtcBlocked") as? Bool
    let mediaDevicesBlocked = try await host.evaluateJavaScript("window.__probe.mediaDevicesBlocked") as? Bool
    let sendBeaconBlocked = try await host.evaluateJavaScript("window.__probe.sendBeaconBlocked") as? Bool
    let filePickerApiBlocked = try await host.evaluateJavaScript("window.__probe.filePickerApiBlocked") as? Bool
    let fileShowPickerBlocked = try await host.evaluateJavaScript("window.__probe.fileShowPickerBlocked") as? Bool
    let popupBlocked = try await host.evaluateJavaScript("window.__probe.popupBlocked") as? Bool
    let storageBlocked = try await host.evaluateJavaScript("window.__probe.storageBlocked") as? Bool
    let handlersCount = try await host.evaluateJavaScript("window.__probe.messageHandlersCount") as? Int
    let shamanFrozen = try await host.evaluateJavaScript("window.__probe.shamanFrozen") as? Bool
    let shamanKeys = try await host.evaluateJavaScript("window.__probe.shamanKeys") as? String
    let shamanIsPreview = try await host.evaluateJavaScript("window.__probe.shamanIsPreview") as? Bool
    let shamanAppearance = try await host.evaluateJavaScript("window.__probe.shamanAppearance") as? String

    #expect(fetchBlocked == true, "external fetch must be blocked")
    #expect(xhrBlocked == true, "external XHR must be blocked")
    #expect(wsBlocked == true, "external WebSocket must be blocked")
    #expect(webrtcBlocked == true, "WebRTC RTCPeerConnection must be blocked in main frame")
    #expect(iframeWebrtcBlocked == true, "WebRTC RTCPeerConnection must be blocked in subframes")
    #expect(mediaDevicesBlocked == true, "navigator.mediaDevices must be blocked")
    #expect(sendBeaconBlocked == true, "navigator.sendBeacon must be blocked")
    #expect(filePickerApiBlocked == true, "showOpenFilePicker must be blocked")
    #expect(fileShowPickerBlocked == true, "<input type=file>.showPicker() must be blocked")
    #expect(popupBlocked == true, "window.open popups must be blocked")
    #expect(storageBlocked == true, "localStorage must be denied under opaque sandbox origin")
    #expect(handlersCount == 0, "zero WKScriptMessageHandlers must be registered")
    #expect(shamanFrozen == true, "window.shaman must be frozen")

    // Trigger `<input type="file">.click()` and `<label>.click()` and confirm NO iOS Photo Library / Files sheet opens.
    _ = try await host.evaluateJavaScript(
      "document.getElementById('file-input').click(); document.getElementById('file-label').click();"
    )
    try await Task.sleep(for: .milliseconds(150))
    #expect(
      hosted.controller.presentedViewController == nil,
      "<input type=file> activation must not present iOS Photo Library, Camera, or Files picker")
    #expect(hosted.window.rootViewController?.presentedViewController == nil)
    #expect(shamanKeys == "appearance,isPreview,ready")
    #expect(shamanIsPreview == false)
    #expect(shamanAppearance == "light")

    // Verify captured asset loaded while non-captured asset failed.
    let assetLoaded = try await waitUntilAsync {
      (try await host.evaluateJavaScript("document.getElementById('captured').naturalWidth") as? Int) == 96
    }
    #expect(assetLoaded, "captured asset must load from custom scheme")
    let missingWidth = try await host.evaluateJavaScript("document.getElementById('missing').naturalWidth") as? Int
    #expect(missingWidth == 0, "non-captured asset must be blocked")

    // Attempting to navigate via external link must be cancelled and keep us on the immutable document URL.
    _ = try await host.evaluateJavaScript("document.getElementById('ext-link').click()")
    try await Task.sleep(for: .milliseconds(150))
    let currentHref = try await host.evaluateJavaScript("window.location.href") as? String
    #expect(currentHref == VisualIsolationPolicy.documentURLString)
  }

  @Test(
    "Live light/dark appearance change updates --shaman-* CSS variables and fires shaman-theme-change without reload")
  func liveAppearanceChangeUpdatesThemeWithoutReload() async throws {
    let html = """
      <!doctype html>
      <html>
      <head>
        <style>
          body { background: var(--shaman-bg); color: var(--shaman-fg); }
        </style>
      </head>
      <body>
        <script>
          window.__state = 42;
          window.__events = [];
          window.addEventListener('shaman-theme-change', (e) => {
            window.__events.push(e.detail.appearance);
          });
        </script>
      </body>
      </html>
      """
    let bundle = VisualDocumentBundle(html: Data(html.utf8), assets: [])
    var hostState: IsolatedVisualHost.State = .loading
    let host = IsolatedVisualHost(bundle: bundle, traitCollection: UITraitCollection(userInterfaceStyle: .light)) {
      hostState = $0
    }
    defer { host.tearDown() }

    let hosted = try HostedInteractiveWindow(size: CGSize(width: 340, height: 420), style: .light) {
      VisualWebViewRepresentable(host: host, scrollInteractive: false)
        .frame(width: 340, height: 360)
    }
    defer { hosted.tearDown() }

    #expect(try await waitUntil { hostState == .ready })
    let lightBg =
      try await host.evaluateJavaScript(
        "getComputedStyle(document.documentElement).getPropertyValue('--shaman-bg').trim()"
      ) as? String
    let lightAppearance = try await host.evaluateJavaScript("window.shaman.appearance") as? String
    #expect(lightAppearance == "light")
    #expect(lightBg?.isEmpty == false)

    // Switch live to dark mode without reloading.
    hosted.window.overrideUserInterfaceStyle = .dark
    hosted.window.layoutIfNeeded()

    let switched = try await waitUntilAsync {
      (try await host.evaluateJavaScript("window.shaman.appearance") as? String) == "dark"
    }
    #expect(switched, "shaman.appearance should update live to dark")

    let darkBg =
      try await host.evaluateJavaScript(
        "getComputedStyle(document.documentElement).getPropertyValue('--shaman-bg').trim()"
      ) as? String
    let datasetTheme = try await host.evaluateJavaScript("document.documentElement.dataset.shamanTheme") as? String
    let events = try await host.evaluateJavaScript("window.__events.join(',')") as? String
    let preservedState = try await host.evaluateJavaScript("window.__state") as? Int

    #expect(darkBg != lightBg, "--shaman-bg should change between light and dark")
    #expect(datasetTheme == "dark")
    #expect(events?.contains("dark") == true, "shaman-theme-change should fire with dark appearance")
    #expect(preservedState == 42, "JS state must survive live appearance change without reload")
  }

  @Test(
    "Same WKWebView instance preserves JS state across expand, rotation, collapse, repeated expansion, and resets on Restart"
  )
  func sameInstancePreservesStateAcrossExpandRotateCollapseAndResetsOnRestart() async throws {
    let preview = prepareVisualPreview(
      visualId: "v-same",
      title: "Interactive latency panel",
      description: "Live counter and region tabs.",
      viewportWidth: 800,
      contentWidth: 800,
      contentHeight: 500,
      capturedHeight: 500,
      truncated: false)
    let png = makeTestPNG(width: 800, height: 500)
    let bundle = FakeConversation.fakeVisualDocumentBundle(
      visualID: "v-same",
      title: "Interactive latency panel",
      accent: .systemBlue)

    let stillStore = VisualStillStore { _ in VisualPayload(mimeType: "image/png", bytes: png) }
    let liveStore = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    let viewer = VisualViewerCoordinator()
    let key = VisualInstanceKey(sessionKey: "s-same", originID: "origin-same", visualID: "v-same")

    let hosted = try HostedInteractiveWindow(size: CGSize(width: 340, height: 680), style: .light) {
      SameInstanceHarness(
        preview: preview,
        stillStore: stillStore,
        liveStore: liveStore,
        viewer: viewer,
        bundle: bundle)
    }
    defer {
      liveStore.releaseSession("s-same")
      hosted.tearDown()
    }

    #expect(try await waitUntil { liveStore.stage(for: key) == .ready })
    let inlineHost = try #require(liveStore.host(for: key))
    let originalWebView = try #require(inlineHost.webView)
    let originalID = ObjectIdentifier(originalWebView)

    // Inline touch scroll must be disabled by default so transcript scrolling stays responsive.
    #expect(originalWebView.scrollView.isScrollEnabled == false)
    #expect(originalWebView.scrollView.panGestureRecognizer.isEnabled == false)

    // Mutate DOM/JS state inline.
    _ = try await inlineHost.evaluateJavaScript(
      "document.getElementById('step-btn').click(); document.getElementById('step-btn').click(); document.querySelector('[data-region=\"EU-West\"]').click();"
    )
    let inlineCount =
      try await inlineHost.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    let inlineRegion =
      try await inlineHost.evaluateJavaScript("document.getElementById('selected-region').textContent") as? String
    #expect(inlineCount == "Count: 2")
    #expect(inlineRegion == "EU-West")

    // Expand into VisualViewerScreen: exact same WKWebView instance must be reparented with scroll enabled & state intact.
    viewer.open(
      originID: "origin-same",
      preview: preview,
      stillStore: stillStore,
      sessionKey: "s-same",
      bundleFetcher: { _ in bundle })
    #expect(
      try await waitUntil {
        liveStore.host(for: key)?.webView?.scrollView.isScrollEnabled == true
      },
      "expanded viewer should enable touch scrolling on the reparented WKWebView")

    let expandedWebView = try #require(liveStore.host(for: key)?.webView)
    #expect(ObjectIdentifier(expandedWebView) == originalID, "expand must reuse the exact same WKWebView instance")
    let expandedCount =
      try await inlineHost.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    #expect(expandedCount == "Count: 2")

    // Increment inside expanded viewer, then rotate portrait -> landscape -> portrait.
    _ = try await inlineHost.evaluateJavaScript("document.getElementById('step-btn').click()")
    hosted.resize(to: CGSize(width: 680, height: 340), horizontalSizeClass: .regular, verticalSizeClass: .compact)
    try await Task.sleep(for: .milliseconds(80))
    hosted.resize(to: CGSize(width: 340, height: 680), horizontalSizeClass: .compact, verticalSizeClass: .regular)
    try await Task.sleep(for: .milliseconds(80))

    let afterRotateWebView = try #require(liveStore.host(for: key)?.webView)
    #expect(ObjectIdentifier(afterRotateWebView) == originalID, "rotation must keep the exact same WKWebView instance")
    let afterRotateCount =
      try await inlineHost.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    #expect(afterRotateCount == "Count: 3")

    // Collapse back to inline card: exact same WKWebView instance returns with state intact and inline scroll off again.
    viewer.dismiss()
    #expect(
      try await waitUntil {
        liveStore.host(for: key)?.webView?.scrollView.isScrollEnabled == false
      },
      "collapsing back inline should return WKWebView with transcript-friendly scroll disabled")
    #expect(ObjectIdentifier(try #require(liveStore.host(for: key)?.webView)) == originalID)
    let collapsedCount =
      try await inlineHost.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    #expect(collapsedCount == "Count: 3")

    // Repeated expansion preserves state again.
    viewer.open(
      originID: "origin-same",
      preview: preview,
      stillStore: stillStore,
      sessionKey: "s-same",
      bundleFetcher: { _ in bundle })
    try await Task.sleep(for: .milliseconds(80))
    #expect(ObjectIdentifier(try #require(liveStore.host(for: key)?.webView)) == originalID)
    let secondExpandCount =
      try await inlineHost.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    #expect(secondExpandCount == "Count: 3")

    // Restart builds a fresh non-persistent WKWebView and resets JS state to Count: 0.
    liveStore.restart(key)
    #expect(try await waitUntil { liveStore.stage(for: key) == .ready })
    let restartedHost = try #require(liveStore.host(for: key))
    let resetCount =
      try await restartedHost.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    let resetRegion =
      try await restartedHost.evaluateJavaScript("document.getElementById('selected-region').textContent") as? String
    #expect(resetCount == "Count: 0")
    #expect(resetRegion == "All")
  }

  @Test("Leaving and reopening a session preserves live WKWebView JS state within the 3-slot window LRU")
  func crossSessionParkPreservesLiveWebViewState() async throws {
    let preview = prepareVisualPreview(
      visualId: "v-cross",
      title: "Cross-session visual",
      description: "State survives session switches within 3 offscreen slots.",
      viewportWidth: 800,
      contentWidth: 800,
      contentHeight: 500,
      capturedHeight: 500,
      truncated: false)
    let png = makeTestPNG(width: 800, height: 500)
    let bundle = FakeConversation.fakeVisualDocumentBundle(
      visualID: "v-cross",
      title: "Cross-session visual",
      accent: .systemGreen)

    let stillStore = VisualStillStore { _ in VisualPayload(mimeType: "image/png", bytes: png) }
    let liveStore = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    let viewer = VisualViewerCoordinator()
    let key = VisualInstanceKey(sessionKey: "s-cross", originID: "origin-same", visualID: "v-cross")
    defer { liveStore.releaseSession("s-cross") }

    // 1. Open Session s-cross and mutate DOM/JS state.
    let firstWindow = try HostedInteractiveWindow(size: CGSize(width: 340, height: 680), style: .light) {
      SameInstanceHarness(
        preview: preview,
        stillStore: stillStore,
        liveStore: liveStore,
        viewer: viewer,
        bundle: bundle,
        sessionKey: "s-cross")
    }
    #expect(try await waitUntil { liveStore.stage(for: key) == .ready })
    let hostBeforeLeave = try #require(liveStore.host(for: key))
    let originalWebViewID = ObjectIdentifier(try #require(hostBeforeLeave.webView))
    _ = try await hostBeforeLeave.evaluateJavaScript(
      "document.getElementById('step-btn').click(); document.getElementById('step-btn').click(); document.querySelector('[data-region=\"US-East\"]').click();"
    )
    let beforeCount =
      try await hostBeforeLeave.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    #expect(beforeCount == "Count: 2")

    // 2. Navigate away from s-cross: SessionStack parks s-cross into the 3-slot offscreen LRU.
    firstWindow.tearDown()
    liveStore.parkSession("s-cross")
    #expect(liveStore.retainedOffscreenCount == 1)
    #expect(liveStore.host(for: key) === hostBeforeLeave)

    // 3. Reopen s-cross in a fresh Session view: exact same WKWebView instance reparents with Count: 2 & US-East intact.
    let secondWindow = try HostedInteractiveWindow(size: CGSize(width: 340, height: 680), style: .light) {
      SameInstanceHarness(
        preview: preview,
        stillStore: stillStore,
        liveStore: liveStore,
        viewer: viewer,
        bundle: bundle,
        sessionKey: "s-cross")
    }
    defer { secondWindow.tearDown() }
    #expect(
      try await waitUntil { liveStore.retainedOffscreenCount == 0 && liveStore.host(for: key)?.webView?.window != nil })
    let hostAfterReturn = try #require(liveStore.host(for: key))
    #expect(ObjectIdentifier(try #require(hostAfterReturn.webView)) == originalWebViewID)
    let afterCount =
      try await hostAfterReturn.evaluateJavaScript("document.getElementById('step-count').textContent") as? String
    let afterRegion =
      try await hostAfterReturn.evaluateJavaScript("document.getElementById('selected-region').textContent") as? String
    #expect(afterCount == "Count: 2")
    #expect(afterRegion == "US-East")
  }

  @Test("Content rule compilation failure fails closed without loading HTML")
  func contentRuleFailureFailsClosed() async throws {
    struct RuleCompileError: Error {}
    let preview = prepareVisualPreview(
      visualId: "v-fail-rule",
      title: "Isolation failure visual",
      description: "Fallback description stays readable.",
      viewportWidth: 640,
      contentWidth: 640,
      contentHeight: 400,
      capturedHeight: 400,
      truncated: false)
    let png = makeTestPNG(width: 640, height: 400)
    let bundle = VisualDocumentBundle(
      html: Data("<!doctype html><html><body>Should never load</body></html>".utf8),
      assets: [])

    let stillStore = VisualStillStore { _ in VisualPayload(mimeType: "image/png", bytes: png) }
    let liveStore = VisualLiveStore(
      displayMode: .interactive,
      maxRetainedOffscreen: 3,
      ruleCompiler: { _, _ in throw RuleCompileError() })
    let key = VisualInstanceKey(sessionKey: "s-rule", originID: "o-rule", visualID: "v-fail-rule")

    let hosted = try HostedInteractiveWindow(size: CGSize(width: 340, height: 600)) {
      VisualPreviewCard(
        preview: preview,
        originID: "o-rule",
        stillStore: stillStore,
        sessionKey: "s-rule",
        bundleFetcher: { _ in bundle }
      )
      .environment(\.visualLiveStore, liveStore)
    }
    defer {
      liveStore.releaseSession("s-rule")
      hosted.tearDown()
    }

    #expect(
      try await waitUntil {
        liveStore.stage(for: key) == .failed(visualWords().interactiveUnavailable)
      },
      "content rule failure must fail closed")
    #expect(liveStore.host(for: key) == nil, "failed host must tear down WKWebView")
    #expect(
      try await waitUntil {
        if case .loaded = stillStore.entry(for: "v-fail-rule") { return true }
        return false
      },
      "still preview fallback must still load")
    #expect(allSubviews(in: hosted.window).compactMap { $0 as? WKWebView }.isEmpty)
  }

  @Test("Web content process termination fails closed to still and recovers cleanly on Restart")
  func webContentTerminationFailsClosedAndRecoversOnRestart() async throws {
    let preview = prepareVisualPreview(
      visualId: "v-term",
      title: "Termination recovery visual",
      description: "Recovers cleanly after WebContent crash.",
      viewportWidth: 640,
      contentWidth: 640,
      contentHeight: 400,
      capturedHeight: 400,
      truncated: false)
    let png = makeTestPNG(width: 640, height: 400)
    let bundle = FakeConversation.fakeVisualDocumentBundle(
      visualID: "v-term",
      title: "Termination recovery visual",
      accent: .systemGreen)

    let stillStore = VisualStillStore { _ in VisualPayload(mimeType: "image/png", bytes: png) }
    let liveStore = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    let key = VisualInstanceKey(sessionKey: "s-term", originID: "o-term", visualID: "v-term")

    let hosted = try HostedInteractiveWindow(size: CGSize(width: 340, height: 600)) {
      VisualPreviewCard(
        preview: preview,
        originID: "o-term",
        stillStore: stillStore,
        sessionKey: "s-term",
        bundleFetcher: { _ in bundle }
      )
      .environment(\.visualLiveStore, liveStore)
    }
    defer {
      liveStore.releaseSession("s-term")
      hosted.tearDown()
    }

    #expect(try await waitUntil { liveStore.stage(for: key) == .ready })
    let host = try #require(liveStore.host(for: key))

    host.simulateProcessTermination()
    #expect(
      try await waitUntil {
        liveStore.stage(for: key) == .failed(visualWords().interactiveTerminated)
      })
    #expect(liveStore.host(for: key) == nil, "terminated WKWebView must be torn down")

    liveStore.restart(key)
    #expect(try await waitUntil { liveStore.stage(for: key) == .ready })
    #expect(liveStore.host(for: key)?.webView != nil, "restart must restore a working WKWebView")
  }
}
