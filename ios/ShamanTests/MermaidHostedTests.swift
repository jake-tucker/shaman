import ShamanCore
import SwiftUI
import Testing
import UIKit

@testable import ShamanUI

@MainActor
private func allScrollViews(in root: UIView) -> [UIScrollView] {
  var result: [UIScrollView] = []
  if let scroll = root as? UIScrollView {
    result.append(scroll)
  }
  for subview in root.subviews {
    result.append(contentsOf: allScrollViews(in: subview))
  }
  return result
}

/// Counts pixels inside `rect` (in `view`'s coordinate space) whose luminance satisfies `predicate`, rendered at
/// scale 2 so crisp 1pt strokes and text glyphs are preserved without downscale blur.
@MainActor
private func countPixels(
  in view: UIView,
  rect: CGRect,
  where predicate: (Double) -> Bool
) -> Int {
  let clamped = rect.intersection(view.bounds)
  guard clamped.width > 2, clamped.height > 2 else { return 0 }
  let scale: CGFloat = 2
  let format = UIGraphicsImageRendererFormat()
  format.scale = scale
  format.opaque = true
  let fullImage = UIGraphicsImageRenderer(size: view.bounds.size, format: format).image { _ in
    view.drawHierarchy(in: view.bounds, afterScreenUpdates: true)
  }
  let pixelRect = CGRect(
    x: clamped.origin.x * scale,
    y: clamped.origin.y * scale,
    width: clamped.size.width * scale,
    height: clamped.size.height * scale
  ).integral
  guard let fullCG = fullImage.cgImage,
    let cropped = fullCG.cropping(to: pixelRect)
  else { return 0 }
  let width = cropped.width
  let height = cropped.height
  var pixels = [UInt8](repeating: 0, count: width * height * 4)
  guard
    let context = CGContext(
      data: &pixels,
      width: width,
      height: height,
      bitsPerComponent: 8,
      bytesPerRow: width * 4,
      space: CGColorSpaceCreateDeviceRGB(),
      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
  else { return 0 }
  context.draw(cropped, in: CGRect(x: 0, y: 0, width: width, height: height))
  var matching = 0
  for index in 0..<(width * height) {
    let base = index * 4
    let r = Double(pixels[base]) / 255.0
    let g = Double(pixels[base + 1]) / 255.0
    let b = Double(pixels[base + 2]) / 255.0
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b
    if predicate(luminance) {
      matching += 1
    }
  }
  return matching
}

/// Polls `condition` until it returns `true` or `timeout` expires, avoiding arbitrary fixed sleeps.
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

@MainActor
private final class HostedMermaid {
  let window: UIWindow
  let controller: UIHostingController<AnyView>
  private(set) var height: CGFloat = 0

  init<V: View>(
    width: CGFloat = 370,
    dynamicTypeSize: DynamicTypeSize = .large,
    style: UIUserInterfaceStyle = .light,
    @ViewBuilder content: () -> V
  ) throws {
    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    window.traitOverrides.userInterfaceStyle = style
    window.traitOverrides.preferredContentSizeCategory = UIContentSizeCategory(dynamicTypeSize)
    var report: (CGFloat) -> Void = { _ in }
    let root = ScrollView {
      content()
        .fixedSize(horizontal: false, vertical: true)
        .onGeometryChange(for: CGFloat.self) {
          $0.size.height
        } action: {
          report($0)
        }
        .frame(width: width, alignment: .leading)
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

  func settle(timeout: Duration = .seconds(5)) async throws {
    var last = height
    var stableSince = ContinuousClock.now
    _ = try await waitUntil(timeout: timeout) {
      if abs(self.height - last) > 0.5 {
        last = self.height
        stableSince = .now
        return false
      }
      return self.height > 0 && ContinuousClock.now - stableSince > .milliseconds(150)
    }
  }

  func tearDown() {
    window.isHidden = true
  }
}

@MainActor @Observable
private final class StreamingMarkdownState {
  var markdown: String

  init(_ markdown: String) {
    self.markdown = markdown
  }
}

@MainActor
private final class MeasuredFrames {
  var heights: [String: CGFloat] = [:]
}

private struct StreamingBlocksHost: View {
  let state: StreamingMarkdownState
  let toggles: MermaidToggleStore

  var body: some View {
    let blocks = agentBlocks(message: "stream-1", markdown: state.markdown)
    WorkAgentBlocksView(blocks: blocks, resolveMarkdown: { state.markdown }, toggles: toggles)
  }
}

@MainActor @Observable
private final class HostedShareSheetState {
  var prepared: MermaidPreparedShare?
  var outcomes: [MermaidShareOutcome] = []
}

private struct HostedShareSheetHost: View {
  let state: HostedShareSheetState

  var body: some View {
    Color.clear
      .sheet(item: Bindable(state).prepared) { prepared in
        MermaidShareSheet(prepared: prepared) { outcome in
          state.prepared = nil
          state.outcomes.append(outcome)
        }
      }
  }
}

/// Finds the first presented `UIActivityViewController` anywhere in `root`'s presentation or child-controller chain.
@MainActor
private func findActivityController(from root: UIViewController?) -> UIActivityViewController? {
  guard let root else { return nil }
  if let activity = root as? UIActivityViewController { return activity }
  for child in root.children {
    if let found = findActivityController(from: child) { return found }
  }
  if let presented = root.presentedViewController {
    return findActivityController(from: presented)
  }
  return nil
}

/// Hosted reader tests verifying native Mermaid rendering inside the app's real window across narrow widths, Dynamic
/// Type sizes, light and dark appearance changes, malformed/oversized fallback, nested lists/blockquotes, Turn work,
/// per-diagram source toggling, and streamed completion.
@Suite(.serialized, .oneWindowAtATime) @MainActor struct MermaidHostedTests {
  private static let flowchartSource = """
    flowchart TD
      A[Receive prompt] --> B{Valid?}
      B -->|Yes| C[Run turn]
      B -->|No| D[Show error]
      C --> E([Complete])
      D --> E
    """

  private static let flowchartFence = "```mermaid\n\(flowchartSource)\n```"

  private static let wideFlowchartFence = """
    ```mermaid
    flowchart LR
      A[Ingress Gateway] --> B[Auth Service] --> C[Session Store] --> D[Transcript Renderer]
    ```
    """

  @Test func rendersCleanlyOnNarrowWidthLayoutWithoutClippingOrZeroHeight() async throws {
    let blocks = agentBlocks(message: "narrow", markdown: "\(Self.flowchartFence)\n\n\(Self.wideFlowchartFence)")
    let host = try HostedMermaid(width: 300) {
      WorkAgentBlocksView(blocks: blocks)
    }
    defer { host.tearDown() }
    try await host.settle()

    #expect(host.height > 150, "expected positive measured height for narrow Mermaid blocks, got \(host.height)")
    let horizontalScrollers = allScrollViews(in: host.controller.view).filter {
      $0.contentSize.width > $0.bounds.width + 1
    }
    #expect(!horizontalScrollers.isEmpty, "expected wide LR flowchart to scroll horizontally on 300pt narrow width")
  }

  @Test func growsForLargerDynamicTypeSizes() async throws {
    let diagram = prepareMermaidDiagram(source: Self.flowchartSource)
    let regular = try HostedMermaid(width: 370, dynamicTypeSize: .large) {
      AgentBlockView(kind: .code, markdown: Self.flowchartFence, model: nil, diagram: diagram, diagramID: "dt-1")
    }
    defer { regular.tearDown() }
    try await regular.settle()
    let regularHeight = regular.height
    regular.tearDown()

    let accessible = try HostedMermaid(width: 370, dynamicTypeSize: .accessibility2) {
      AgentBlockView(kind: .code, markdown: Self.flowchartFence, model: nil, diagram: diagram, diagramID: "dt-1")
    }
    defer { accessible.tearDown() }
    try await accessible.settle()

    #expect(regularHeight > 80)
    #expect(
      accessible.height > regularHeight,
      "expected accessibility2 (\(accessible.height)) taller than large (\(regularHeight))")
  }

  @Test func adaptsToLightAndDarkAppearanceChanges() async throws {
    // Crop strictly to the inner horizontal `UIScrollView` (which contains ONLY the Mermaid diagram image — no header
    // text or toggle button). On iOS MermaidKit draws dark ink (`#000000`) in light mode and white ink (`#FFFFFF`) in
    // dark mode over the card surface, so:
    // - in `.light`, the diagram image must draw dark ink pixels (`luminance < 0.25`) — fails if pinned to `.dark`;
    // - in `.dark`, the diagram image must draw bright white ink pixels (`luminance > 0.70`) — fails immediately if
    //   `colorScheme: .light` were pinned inside `MermaidDiagramBlock.body`, because dark ink on a dark card produces
    //   zero pixels above 0.70 luminance.
    let diagram = prepareMermaidDiagram(
      source: "flowchart LR\n  A[Ingress Gateway] --> B[Auth Service] --> C[Session Store] --> D[Transcript Renderer]")
    let host = try HostedMermaid(width: 320, style: .light) {
      MermaidDiagramBlock(diagram: diagram, diagramID: "appearance-1")
    }
    defer { host.tearDown() }
    try await host.settle()

    let diagramScroll = try #require(
      allScrollViews(in: host.controller.view).first { $0.contentSize.width > $0.bounds.width + 1 },
      "expected inner horizontal diagram scroll view containing only the rendered Mermaid image")
    let diagramRect = diagramScroll.convert(diagramScroll.bounds, to: host.controller.view)

    let lightModeDarkInk = countPixels(in: host.controller.view, rect: diagramRect) { $0 < 0.25 }
    #expect(
      lightModeDarkInk > 100,
      "expected dark ink strokes/labels in light-mode diagram image, got \(lightModeDarkInk) pixels")

    host.window.traitOverrides.userInterfaceStyle = .dark
    var darkModeBrightInk = 0
    let darkInkAppeared = try await waitUntil {
      let currentRect = diagramScroll.convert(diagramScroll.bounds, to: host.controller.view)
      darkModeBrightInk = countPixels(in: host.controller.view, rect: currentRect) { $0 > 0.70 }
      return darkModeBrightInk > 100
    }
    #expect(
      darkInkAppeared,
      "expected bright white ink strokes/labels in dark-mode diagram image, got \(darkModeBrightInk) pixels")
  }

  @Test func malformedAndOversizedInputFallBackToReadableSourceWithReason() async throws {
    let malformed = prepareMermaidDiagram(source: "foobarChart\n  alpha -> beta")
    if case .fallback(let reason) = MermaidRenderEngine.render(diagram: malformed, colorScheme: .light) {
      #expect(reason == "Unsupported diagram type: foobarChart")
    } else {
      Issue.record("expected malformed Mermaid input to fall back")
    }

    var oversizedSource = "flowchart TD\n"
    for i in 0..<410 {
      oversizedSource += "  N\(i)[Step \(i)] --> N\(i + 1)[Step \(i + 1)]\n"
    }
    let oversized = prepareMermaidDiagram(source: oversizedSource)
    if case .fallback(let reason) = MermaidRenderEngine.render(diagram: oversized, colorScheme: .light) {
      #expect(reason == "Diagram exceeds limit of 400 items")
    } else {
      Issue.record("expected 410-edge flowchart to fall back instead of shrinking")
    }

    let host = try HostedMermaid(width: 370) {
      MermaidDiagramBlock(diagram: malformed, diagramID: "malformed-1")
    }
    defer { host.tearDown() }
    try await host.settle()
    #expect(host.height > 60 && host.height < 220, "unexpected malformed fallback height \(host.height)")
  }

  @Test func rendersNestedMermaidInBlockquotesAndListsWithReferenceLinksInTurnWork() async throws {
    let markdown = """
      > Quoted note citing [the docs][d].
      >
      > ```mermaid
      > flowchart TD
      >   Q1[Quoted] --> Q2[Drawn]
      > ```

      1. Step citing [the docs][d]:

         ```mermaid
         flowchart LR
           L1[Listed] --> L2[Drawn]
         ```

      2. Final step citing [the docs][d].

      [d]: https://docs.example
      """
    let blocks = agentBlocks(message: "work-msg", markdown: markdown)
    let diagrams = blocks.compactMap(\.diagram)
    #expect(diagrams.count == 2)

    let toggles = MermaidToggleStore()
    let host = try HostedMermaid(width: 370) {
      WorkAgentBlocksView(blocks: blocks, toggles: toggles)
    }
    defer { host.tearDown() }
    try await host.settle()
    #expect(host.height > 200, "expected nested quoted and listed diagrams to render cleanly, got \(host.height)")
  }

  @Test func togglesSourceIndependentlyPerDiagram() async throws {
    let toggles = MermaidToggleStore()
    let measured = MeasuredFrames()
    let d1 = prepareMermaidDiagram(source: Self.flowchartSource)
    let d2 = prepareMermaidDiagram(
      source: "flowchart LR\n  A[Ingress Gateway] --> B[Auth Service] --> C[Session Store] --> D[Transcript Renderer]")

    let host = try HostedMermaid(width: 370) {
      VStack(alignment: .leading, spacing: 12) {
        AgentBlockView(
          kind: .code, markdown: Self.flowchartFence, model: nil, diagram: d1, diagramID: "d1", mermaidToggles: toggles
        )
        .onGeometryChange(for: CGFloat.self) {
          $0.size.height
        } action: {
          measured.heights["d1"] = $0
        }
        AgentBlockView(
          kind: .code, markdown: Self.wideFlowchartFence, model: nil, diagram: d2, diagramID: "d2",
          mermaidToggles: toggles
        )
        .onGeometryChange(for: CGFloat.self) {
          $0.size.height
        } action: {
          measured.heights["d2"] = $0
        }
      }
    }
    defer { host.tearDown() }
    try await host.settle()

    let initialD1 = try #require(measured.heights["d1"])
    let initialD2 = try #require(measured.heights["d2"])
    #expect(initialD1 > 150)
    #expect(initialD2 > 70)

    toggles.toggle("d1")
    let d1Shrank = try await waitUntil {
      guard let current = measured.heights["d1"] else { return false }
      return current < initialD1 - 40
    }
    #expect(d1Shrank, "toggling d1 to source should shrink d1 from \(initialD1)")
    #expect(
      abs((measured.heights["d2"] ?? 0) - initialD2) < 1,
      "toggling d1 must leave d2 untouched")

    toggles.toggle("d1")
    let d1Restored = try await waitUntil {
      guard let current = measured.heights["d1"] else { return false }
      return abs(current - initialD1) < 2
    }
    #expect(d1Restored, "toggling d1 back to diagram should restore its height")
  }

  @Test func streamedCompletionTransitionsFromCodeSourceToDrawnDiagram() async throws {
    let incomplete = "```mermaid\nflowchart TD\n  A[Start] --> B[Middle]\n  B --> C[Done]"
    let state = StreamingMarkdownState(incomplete)
    let toggles = MermaidToggleStore()

    let host = try HostedMermaid(width: 370) {
      StreamingBlocksHost(state: state, toggles: toggles)
    }
    defer { host.tearDown() }
    try await host.settle()
    let streamingHeight = host.height
    #expect(streamingHeight > 20)

    state.markdown = "\(incomplete)\n```"
    let grew = try await waitUntil {
      host.height > streamingHeight + 60
    }
    #expect(
      grew,
      "closing the Mermaid fence should transition from plain source (\(streamingHeight)) to drawn diagram (\(host.height))"
    )
  }

  @Test func viewerPresentsRotatesSharesCancelsAndRestoresFocusToOriginatingDiagram() async throws {
    let diagram1 = prepareMermaidDiagram(source: "flowchart LR\n  A[One] --> B[Two]")
    let diagram2 = prepareMermaidDiagram(
      source: """
        ---
        title: Request flow
        ---
        flowchart LR
          Client[iOS] --> Server[API] --> DB[(Store)]
        """)
    let fullMarkdown = """
      Intro paragraph.

      ```mermaid
      ---
      title: Request flow
      ---
      flowchart LR
        Client[iOS] --> Server[API] --> DB[(Store)]
      ```
      """

    let coordinator = MermaidViewerCoordinator()
    var copiedTexts: [String] = []
    var copiedPNGs: [Data] = []
    var sharedPayloads: [MermaidExportPayload] = []
    var focusRestoredTo: [(String, Any?)] = []

    let actions = MermaidActionHandlers(
      copyText: { copiedTexts.append($0) },
      copyPNG: { copiedPNGs.append($0) },
      share: { payload, finish in
        sharedPayloads.append(payload)
        // Simulate user cancelling the native share sheet.
        finish(.cancelled)
      },
      restoreFocus: { targetID, element in
        focusRestoredTo.append((targetID, element))
      }
    )

    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    window.frame = CGRect(x: 0, y: 0, width: 390, height: 844)
    let rootView = VStack(spacing: 16) {
      MermaidDiagramBlock(
        diagram: diagram1, diagramID: "msg#1", resolveMarkdown: { "```mermaid\n\(diagram1.source)\n```" })
      MermaidDiagramBlock(diagram: diagram2, diagramID: "msg#2", resolveMarkdown: { fullMarkdown })
    }
    .padding()
    .environment(\.mermaidViewer, coordinator)
    .environment(\.mermaidActions, actions)
    .fullScreenCover(
      item: Bindable(coordinator).presented,
      onDismiss: coordinator.handleCoverDismissed
    ) { presentation in
      MermaidViewerScreen(presentation: presentation) {
        coordinator.dismiss()
      }
      .environment(\.mermaidActions, actions)
    }

    let controller = UIHostingController(rootView: rootView)
    window.rootViewController = controller
    window.windowLevel = .alert + 1
    window.makeKeyAndVisible()
    defer { window.isHidden = true }

    // Open the viewer from diagram #2 specifically.
    coordinator.open(originID: "msg#2", diagram: diagram2, resolveMarkdown: { fullMarkdown })
    let coverPresented = try await waitUntil {
      controller.presentedViewController != nil
    }
    #expect(coverPresented, "expanded viewer should present as a full-screen cover")

    // Simulate portrait -> landscape -> portrait rotation while the viewer remains open.
    window.frame = CGRect(x: 0, y: 0, width: 844, height: 390)
    window.layoutIfNeeded()
    try await Task.sleep(for: .milliseconds(100))
    #expect(controller.presentedViewController != nil, "viewer must stay mounted across portrait -> landscape rotation")

    window.frame = CGRect(x: 0, y: 0, width: 390, height: 844)
    window.layoutIfNeeded()
    try await Task.sleep(for: .milliseconds(100))
    #expect(controller.presentedViewController != nil, "viewer must stay mounted across landscape -> portrait rotation")

    // Exercise the shared `MermaidActionSession` share path used by the viewer for both SVG and PNG and verify
    // cancellation keeps the viewer open with no error status.
    let session = MermaidActionSession()
    let words = mermaidWords()
    session.share(
      format: .svg, diagram: diagram2, colorScheme: .light, contrast: .standard, dynamicTypeSize: .large,
      actions: actions, words: words, statusStands: .seconds(60))
    session.share(
      format: .png, diagram: diagram2, colorScheme: .light, contrast: .standard, dynamicTypeSize: .large,
      actions: actions, words: words, statusStands: .seconds(60))
    #expect(sharedPayloads.count == 2)
    #expect(sharedPayloads[0].filename == "request-flow.svg")
    #expect(MermaidExporter.isValidSVG(sharedPayloads[0].data))
    #expect(sharedPayloads[1].filename == "request-flow.png")
    #expect(MermaidExporter.isValidPNG(sharedPayloads[1].data))
    #expect(session.statusMessage == nil, "cancelled share must not display an error status")
    #expect(controller.presentedViewController != nil, "cancelling share must keep the viewer open")

    // Dismiss the viewer and verify focus restoration targets ONLY diagram #2's real accessibility element.
    coordinator.dismiss()
    let coverDismissed = try await waitUntil {
      controller.presentedViewController == nil
    }
    #expect(coverDismissed)

    let focusReturned = try await waitUntil {
      !focusRestoredTo.isEmpty
    }
    #expect(focusReturned, "closing the viewer must restore accessibility focus to the originating diagram")
    #expect(focusRestoredTo.count == 1)
    #expect(focusRestoredTo.first?.0 == "msg#2")
    let restoredElement = try #require(focusRestoredTo.first?.1 as? NSObject)
    #expect(restoredElement.isAccessibilityElement, "restored focus target must be a real accessibility element")
    #expect(
      (restoredElement as? any UIAccessibilityIdentification)?.accessibilityIdentifier == "mermaid.expand"
        || restoredElement.accessibilityLabel == diagram2.expandLabel)
    #expect(copiedTexts.isEmpty && copiedPNGs.isEmpty)
  }

  @Test func copyMarkdownAfterStreamingCopiesLatestFullMessageWithFencesIntact() async throws {
    let fence = "```mermaid\nflowchart TD\n  A[Receive] --> B[Process]\n```"
    let partial = "Intro.\n\n\(fence)\n\nStill streaming..."
    let completed = "Intro.\n\n\(fence)\n\nFinal summary with full answer."

    let state = StreamingMarkdownState(partial)
    let toggles = MermaidToggleStore()
    let coordinator = MermaidViewerCoordinator()
    var copied: [String] = []
    let actions = MermaidActionHandlers(
      copyText: { copied.append($0) }, copyPNG: { _ in }, share: nil, restoreFocus: nil)

    let host = try HostedMermaid(width: 370) {
      WorkAgentBlocksView(
        blocks: agentBlocks(message: "stream-copy", markdown: state.markdown),
        resolveMarkdown: { state.markdown },
        toggles: toggles
      )
      .environment(\.mermaidViewer, coordinator)
      .environment(\.mermaidActions, actions)
    }
    defer { host.tearDown() }
    try await host.settle()

    let diagram = try #require(
      agentBlocks(message: "stream-copy", markdown: state.markdown).compactMap(\.diagram).first)
    coordinator.open(originID: "stream-copy:0", diagram: diagram, resolveMarkdown: { state.markdown })

    // Stream completes AFTER the inline block was rendered and the viewer was opened.
    state.markdown = completed
    let latest = try #require(coordinator.presented?.resolveMarkdown())
    let actionSession = MermaidActionSession()
    actionSession.copyMarkdown(latest, actions: actions, words: mermaidWords(), statusStands: .seconds(60))

    #expect(copied == [completed])
    #expect(copied.first?.contains("```mermaid") == true)
    #expect(copied.first?.contains("Final summary with full answer.") == true)
  }

  @Test func shippedMermaidShareSheetCleansUpOnCancelAndSwipeDismiss() async throws {
    let diagram = prepareMermaidDiagram(source: "flowchart TD\n  A[Start] --> B[End]")
    let scene = try #require(UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }.first)
    let window = UIWindow(windowScene: scene)
    let state = HostedShareSheetState()
    let controller = UIHostingController(rootView: HostedShareSheetHost(state: state))
    window.rootViewController = controller
    window.windowLevel = .alert + 1
    window.makeKeyAndVisible()
    defer { window.isHidden = true }

    // 1. Standard cancellation via UIActivityViewController completion handler.
    let svgPayload = try #require(MermaidExporter.svgPayload(for: diagram, colorScheme: .light))
    let preparedCancel = try MermaidPreparedShare.writeTemporaryFile(for: svgPayload)
    let cancelDir = preparedCancel.directoryURL
    #expect(FileManager.default.fileExists(atPath: preparedCancel.fileURL.path))
    state.prepared = preparedCancel

    let cancelPresented = try await waitUntil { findActivityController(from: controller) != nil }
    #expect(cancelPresented, "MermaidShareSheet should present a UIActivityViewController")
    let cancelVC = try #require(findActivityController(from: controller))
    cancelVC.completionWithItemsHandler?(nil, false, nil, nil)
    let cancelFinished = try await waitUntil { state.outcomes.count == 1 }
    #expect(cancelFinished)
    #expect(state.outcomes.first == .cancelled)
    #expect(!FileManager.default.fileExists(atPath: cancelDir.path))
    let cancelDismissed = try await waitUntil { findActivityController(from: controller) == nil }
    #expect(cancelDismissed)

    // 2. Swipe-dismissal where UIActivityViewController's completion handler does NOT fire before dismantle/deinit.
    let pngPayload = try #require(MermaidExporter.pngPayload(for: diagram, colorScheme: .light))
    let preparedSwipe = try MermaidPreparedShare.writeTemporaryFile(for: pngPayload)
    let swipeDir = preparedSwipe.directoryURL
    #expect(FileManager.default.fileExists(atPath: preparedSwipe.fileURL.path))
    state.prepared = preparedSwipe

    let swipePresented = try await waitUntil { findActivityController(from: controller) != nil }
    #expect(swipePresented, "MermaidShareSheet should present a UIActivityViewController for PNG")
    // Dismiss the sheet directly without calling completionWithItemsHandler (matching interactive swipe-dismiss).
    state.prepared = nil
    let swipeCleaned = try await waitUntil {
      findActivityController(from: controller) == nil && !FileManager.default.fileExists(atPath: swipeDir.path)
    }
    #expect(swipeCleaned, "swipe-dismissing MermaidShareSheet must remove the temporary share file")
    #expect(state.outcomes.count == 2)
    #expect(state.outcomes.last == .cancelled)

    // 3. Completed share reports `.completed` synchronously before dismantle (even when dismantled immediately after)
    // and removes the temporary share file.
    let completedPayload = try #require(MermaidExporter.svgPayload(for: diagram, colorScheme: .light))
    let preparedCompleted = try MermaidPreparedShare.writeTemporaryFile(for: completedPayload)
    let completedDir = preparedCompleted.directoryURL
    #expect(FileManager.default.fileExists(atPath: preparedCompleted.fileURL.path))
    state.prepared = preparedCompleted

    let completedPresented = try await waitUntil { findActivityController(from: controller) != nil }
    #expect(completedPresented, "MermaidShareSheet should present a UIActivityViewController for completed share")
    let completedVC = try #require(findActivityController(from: controller))
    completedVC.completionWithItemsHandler?(.copyToPasteboard, true, nil, nil)
    // Trigger dismantle immediately on the next line to prove `.completed` wins over `dismantleUIViewController`.
    state.prepared = nil
    let completedCleaned = try await waitUntil {
      findActivityController(from: controller) == nil && !FileManager.default.fileExists(atPath: completedDir.path)
    }
    #expect(completedCleaned, "completed share must clean up the temporary share file")
    #expect(state.outcomes.count == 3)
    #expect(state.outcomes.last == .completed(activityType: UIActivity.ActivityType.copyToPasteboard.rawValue))
  }
}
