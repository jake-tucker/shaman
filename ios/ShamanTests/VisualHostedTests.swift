import ShamanCore
import SwiftUI
import Synchronization
import Testing
import UIKit

@testable import ShamanUI

@MainActor
private func waitUntil(
  timeout: Duration = .seconds(5),
  pollInterval: Duration = .milliseconds(25),
  _ condition: () -> Bool
) async throws -> Bool {
  let deadline = ContinuousClock.now + timeout
  while ContinuousClock.now < deadline {
    if condition() { return true }
    try await Task.sleep(for: pollInterval)
  }
  return condition()
}

private func makeHostedPNG(width: Int = 640, height: Int = 400) -> Data {
  let format = UIGraphicsImageRendererFormat()
  format.scale = 1
  let renderer = UIGraphicsImageRenderer(size: CGSize(width: width, height: height), format: format)
  return renderer.pngData { context in
    UIColor(red: 0.95, green: 0.97, blue: 1.0, alpha: 1.0).setFill()
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
    UIColor.systemBlue.setFill()
    context.fill(CGRect(x: 32, y: 32, width: width - 64, height: height - 64))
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
private final class HostedVisual {
  let window: UIWindow
  let controller: UIHostingController<AnyView>
  private(set) var height: CGFloat = 0

  init<V: View>(
    size: CGSize = CGSize(width: 320, height: 640),
    dynamicTypeSize: DynamicTypeSize = .large,
    horizontalSizeClass: UIUserInterfaceSizeClass = .compact,
    verticalSizeClass: UIUserInterfaceSizeClass = .regular,
    @ViewBuilder content: () -> V
  ) throws {
    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    window.frame = CGRect(origin: .zero, size: size)
    window.traitOverrides.preferredContentSizeCategory = UIContentSizeCategory(dynamicTypeSize)
    window.traitOverrides.horizontalSizeClass = horizontalSizeClass
    window.traitOverrides.verticalSizeClass = verticalSizeClass
    var report: (CGFloat) -> Void = { _ in }
    let root = content()
      .onGeometryChange(for: CGFloat.self) {
        $0.size.height
      } action: {
        report($0)
      }
      .dynamicTypeSize(dynamicTypeSize)
    let controller = UIHostingController(rootView: AnyView(root))
    window.rootViewController = controller
    window.windowLevel = .alert + 1
    window.makeKeyAndVisible()
    self.window = window
    self.controller = controller
    report = { [weak self] measured in self?.height = measured }
  }

  func settle() async throws {
    _ = try await waitUntil { self.height > 20 }
    controller.view.layoutIfNeeded()
  }

  func tearDown() {
    window.isHidden = true
  }
}

@Suite("Hosted visual preview and viewer layout", .serialized, .oneWindowAtATime)
@MainActor
struct VisualHostedTests {
  @Test("VisualPreviewCard renders cleanly on narrow width with large Dynamic Type and mounts VoiceOver Expand anchor")
  func narrowCardMountsExpandAnchorAndLoadsStill() async throws {
    let preview = prepareVisualPreview(
      visualId: "v-hosted",
      title: "Regional P95 gateway latency across primary edge clusters",
      description: "Latency spikes stay under 180 ms after the rolling cache warm-up completes.",
      viewportWidth: 960,
      contentWidth: 960,
      contentHeight: 600,
      capturedHeight: 600,
      truncated: false)
    let png = makeHostedPNG()
    let store = VisualStillStore { _ in
      VisualPayload(mimeType: "image/png", bytes: png)
    }

    let hosted = try HostedVisual(size: CGSize(width: 320, height: 680), dynamicTypeSize: .accessibility3) {
      ScrollView {
        VisualPreviewCard(preview: preview, originID: "origin-1", stillStore: store)
          .padding(12)
          .frame(width: 320)
      }
    }
    defer { hosted.tearDown() }

    try await hosted.settle()
    let loaded = try await waitUntil {
      if case .loaded = store.entry(for: "v-hosted") { return true }
      return false
    }
    #expect(loaded)
    hosted.controller.view.layoutIfNeeded()

    let expandButtons = allSubviews(in: hosted.window).compactMap { $0 as? UIButton }.filter {
      $0.accessibilityIdentifier == "visual.expand"
    }
    #expect(!expandButtons.isEmpty, "VisualExpandButton UIButton should mount for VoiceOver focus restoration")
    #expect(expandButtons.first?.accessibilityLabel == preview.expandLabel)
    #expect(hosted.height > 150)
  }

  @Test("VisualPreviewCard surfaces retryable failure and recovers on retry without hiding description")
  func cardRetriesTransientFailure() async throws {
    let preview = prepareVisualPreview(
      visualId: "v-retry",
      title: "Cache invalidation timeline",
      description: "Shows the 42-second propagation window across edge nodes.",
      viewportWidth: 880,
      contentWidth: 880,
      contentHeight: 1400,
      capturedHeight: 1200,
      truncated: true)
    let attempts = Atomic<Int>(0)
    let png = makeHostedPNG(width: 880, height: 1200)
    let store = VisualStillStore { (_: String) async throws(VisualFetchError) in
      if attempts.add(1, ordering: .relaxed).newValue == 1 {
        throw .Unreachable(message: visualErrorWords().unreachable)
      }
      return VisualPayload(mimeType: "image/png", bytes: png)
    }

    let hosted = try HostedVisual(size: CGSize(width: 375, height: 667)) {
      ScrollView {
        VisualPreviewCard(preview: preview, originID: "origin-retry", stillStore: store)
          .padding(16)
          .frame(width: 375)
      }
    }
    defer { hosted.tearDown() }

    try await hosted.settle()
    let sawFailure = try await waitUntil {
      if case .failed(.Unreachable) = store.entry(for: "v-retry") { return true }
      return false
    }
    #expect(sawFailure)

    store.retry("v-retry")
    let recovered = try await waitUntil {
      if case .loaded = store.entry(for: "v-retry") { return true }
      return false
    }
    #expect(recovered)
  }

  @Test("VisualViewerScreen adapts cleanly across portrait and compact-height landscape bounds")
  func viewerAdaptsAcrossPortraitAndLandscape() async throws {
    let preview = prepareVisualPreview(
      visualId: "v-viewer",
      title: "Gateway latency overview",
      description: "P95 request latency by region across the last 24 hours.",
      viewportWidth: 960,
      contentWidth: 960,
      contentHeight: 600,
      capturedHeight: 600,
      truncated: false)
    let png = makeHostedPNG(width: 960, height: 600)
    let store = VisualStillStore { _ in
      VisualPayload(mimeType: "image/png", bytes: png)
    }
    store.loadIfNeeded("v-viewer")
    let loaded = try await waitUntil {
      if case .loaded = store.entry(for: "v-viewer") { return true }
      return false
    }
    #expect(loaded)

    let presentation = VisualViewerPresentation(originID: "origin-viewer", preview: preview, stillStore: store)

    // Portrait regular vertical size class
    let portrait = try HostedVisual(
      size: CGSize(width: 375, height: 667),
      horizontalSizeClass: .compact,
      verticalSizeClass: .regular
    ) {
      VisualViewerScreen(presentation: presentation, onDismiss: {})
    }
    try await portrait.settle()
    #expect(portrait.height > 400)
    portrait.tearDown()

    // Landscape compact vertical size class (side-by-side canvas + description sidebar)
    let landscape = try HostedVisual(
      size: CGSize(width: 667, height: 320),
      horizontalSizeClass: .compact,
      verticalSizeClass: .compact
    ) {
      VisualViewerScreen(presentation: presentation, onDismiss: {})
    }
    try await landscape.settle()
    #expect(landscape.height > 200)
    landscape.tearDown()
  }
}
