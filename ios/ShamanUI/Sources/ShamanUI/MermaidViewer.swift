import CoreGraphics
import MermaidLayout
import MermaidRender
import ShamanCore
import SwiftUI
import UIKit

/// Pure zoom, pan, fit, reset, and viewport-resize state for the expanded Mermaid viewer.
///
/// Keeping viewport math in a `Sendable` value type makes pinch/button zoom bounds, pan clamping, fit vs. 100% reset,
/// and orientation/size changes deterministic and directly unit-testable.
public struct MermaidViewport: Equatable, Sendable {
  public static let minZoomFloor: CGFloat = 0.01
  public static let defaultMinZoom: CGFloat = 0.25
  public static let maxZoom: CGFloat = 8.0
  public static let zoomStep: CGFloat = 1.25
  public static let panStep: CGFloat = 64.0
  public static let fitPadding: CGFloat = 16.0
  public static let maxFitZoom: CGFloat = 2.0

  public var contentSize: CGSize
  public var viewportSize: CGSize
  public private(set) var zoom: CGFloat
  public private(set) var offset: CGSize
  public private(set) var isFitted: Bool

  public init(contentSize: CGSize, viewportSize: CGSize = .zero) {
    self.contentSize = CGSize(width: max(contentSize.width, 1), height: max(contentSize.height, 1))
    self.viewportSize = viewportSize
    self.zoom = 1.0
    self.offset = .zero
    self.isFitted = true
    if viewportSize.width > 0, viewportSize.height > 0 {
      fit()
    }
  }

  /// Scale that fits the entire diagram inside `viewportSize` with padding, never cropping wide or tall diagrams.
  public var fitScale: CGFloat {
    guard viewportSize.width > 0, viewportSize.height > 0 else { return 1.0 }
    let availableWidth = max(viewportSize.width - Self.fitPadding * 2, 1)
    let availableHeight = max(viewportSize.height - Self.fitPadding * 2, 1)
    let raw = min(availableWidth / contentSize.width, availableHeight / contentSize.height)
    return min(max(raw, Self.minZoomFloor), Self.maxFitZoom)
  }

  /// Minimum interactive zoom factor: `defaultMinZoom` normally, or `fitScale` when a large diagram fits below 25%.
  public var minZoom: CGFloat {
    min(fitScale, Self.defaultMinZoom)
  }

  /// Rounded percentage readout displayed in the toolbar and spoken by VoiceOver.
  public var zoomPercent: Int {
    Int((zoom * 100).rounded())
  }

  public var canZoomIn: Bool {
    zoom < Self.maxZoom - 0.001
  }

  public var canZoomOut: Bool {
    zoom > minZoom + 0.001
  }

  /// Fits the entire diagram inside the viewport and centers it.
  public mutating func fit() {
    zoom = fitScale
    offset = .zero
    isFitted = true
  }

  /// Resets the diagram to native 100% scale, centered.
  public mutating func reset() {
    zoom = 1.0
    offset = .zero
    isFitted = false
  }

  /// Steps zoom up by `zoomStep`, clamping at `maxZoom`.
  public mutating func zoomIn() {
    setZoom(zoom * Self.zoomStep)
  }

  /// Steps zoom down by `zoomStep`, clamping at `minZoom`.
  public mutating func zoomOut() {
    setZoom(zoom / Self.zoomStep)
  }

  /// Sets an explicit zoom factor, rescaling any active pan offset proportionally and clamping both.
  public mutating func setZoom(_ target: CGFloat) {
    let clamped = min(max(target, minZoom), Self.maxZoom)
    let ratio = zoom > 0 ? clamped / zoom : 1.0
    zoom = clamped
    let scaledOffset = CGSize(width: offset.width * ratio, height: offset.height * ratio)
    offset = clampedOffset(scaledOffset, zoom: clamped)
    isFitted = false
  }

  /// Computes the live zoom and offset during an active pinch and/or drag gesture using the exact same proportional
  /// offset scaling and clamping as `setZoom(_:)` and `pan(by:)`, eliminating any visual jump when a gesture releases.
  public func preview(pinchScale: CGFloat = 1.0, dragTranslation: CGSize = .zero) -> (zoom: CGFloat, offset: CGSize) {
    let targetZoom = min(max(zoom * pinchScale, minZoom), Self.maxZoom)
    let ratio = zoom > 0 ? targetZoom / zoom : 1.0
    let candidate = CGSize(
      width: offset.width * ratio + dragTranslation.width,
      height: offset.height * ratio + dragTranslation.height)
    return (targetZoom, clampedOffset(candidate, zoom: targetZoom))
  }

  /// Applies a pan translation in viewport points, clamping so the diagram stays reachable.
  public mutating func pan(by delta: CGSize) {
    let next = CGSize(width: offset.width + delta.width, height: offset.height + delta.height)
    offset = clampedOffset(next, zoom: zoom)
    isFitted = false
  }

  /// Accessible step pan revealing more of the left side of the diagram.
  public mutating func panLeft() {
    pan(by: CGSize(width: Self.panStep, height: 0))
  }

  /// Accessible step pan revealing more of the right side of the diagram.
  public mutating func panRight() {
    pan(by: CGSize(width: -Self.panStep, height: 0))
  }

  /// Accessible step pan revealing more of the top of the diagram.
  public mutating func panUp() {
    pan(by: CGSize(width: 0, height: Self.panStep))
  }

  /// Accessible step pan revealing more of the bottom of the diagram.
  public mutating func panDown() {
    pan(by: CGSize(width: 0, height: -Self.panStep))
  }

  /// Updates the viewport when rotating between portrait and landscape or changing width class.
  ///
  /// When fitted, recalculates `fitScale` so the full diagram continues to fit cleanly; when manually zoomed or
  /// panned, preserves the user's zoom and re-clamps `offset` into the new bounds.
  public mutating func resizeViewport(to newSize: CGSize) {
    guard newSize.width > 1, newSize.height > 1 else { return }
    let firstSize = viewportSize.width <= 1 || viewportSize.height <= 1
    viewportSize = newSize
    if firstSize || isFitted {
      fit()
    } else {
      zoom = min(max(zoom, minZoom), Self.maxZoom)
      offset = clampedOffset(offset, zoom: zoom)
    }
  }

  /// Updates content size (for example after a Dynamic Type change), preserving fit or re-clamping pan.
  public mutating func updateContentSize(_ newSize: CGSize) {
    guard newSize.width > 0, newSize.height > 0 else { return }
    contentSize = newSize
    if isFitted {
      fit()
    } else {
      zoom = min(max(zoom, minZoom), Self.maxZoom)
      offset = clampedOffset(offset, zoom: zoom)
    }
  }

  /// Clamps a candidate offset (including live drag preview) so the diagram never vanishes offscreen.
  public func clampedOffset(_ raw: CGSize, zoom candidateZoom: CGFloat? = nil) -> CGSize {
    let activeZoom = candidateZoom ?? zoom
    guard viewportSize.width > 0, viewportSize.height > 0 else { return raw }
    let scaledWidth = contentSize.width * activeZoom
    let scaledHeight = contentSize.height * activeZoom
    let limitX = max((scaledWidth - viewportSize.width) / 2 + 48, min(scaledWidth / 2, viewportSize.width * 0.35))
    let limitY = max((scaledHeight - viewportSize.height) / 2 + 48, min(scaledHeight / 2, viewportSize.height * 0.35))
    return CGSize(
      width: min(max(raw.width, -limitX), limitX),
      height: min(max(raw.height, -limitY), limitY))
  }
}

/// One expanded Mermaid diagram presented in the full viewer.
struct MermaidViewerPresentation: Identifiable, Equatable {
  let id = UUID()
  /// Stable ID of the inline diagram that opened the viewer, used to restore accessibility focus on dismissal.
  let originID: String
  let diagram: ShamanCore.MermaidDiagram
  /// Live lookup returning the latest original Markdown (keeping original Mermaid fences intact) for Copy Markdown.
  let resolveMarkdown: @MainActor () -> String?
  let initialShowingSource: Bool

  static func == (lhs: Self, rhs: Self) -> Bool {
    lhs.id == rhs.id && lhs.originID == rhs.originID && lhs.diagram == rhs.diagram
      && lhs.initialShowingSource == rhs.initialShowingSource
  }
}

/// Window- or screen-scoped coordinator that presents the expanded Mermaid viewer above `Columns` (surviving
/// `ConversationList` reuse and portrait/landscape split-view transitions) and requests accessibility focus
/// restoration back to the originating inline diagram when the viewer closes.
@MainActor @Observable
final class MermaidViewerCoordinator {
  struct FocusRequest: Equatable {
    let targetID: String
    let generation: UInt64
  }

  var presented: MermaidViewerPresentation?
  private(set) var focusRequest: FocusRequest?
  @ObservationIgnored private var generation: UInt64 = 0
  @ObservationIgnored private var pendingOriginID: String?

  func open(
    originID: String, diagram: ShamanCore.MermaidDiagram, resolveMarkdown: @escaping @MainActor () -> String?,
    showingSource: Bool = false
  ) {
    pendingOriginID = originID
    presented = MermaidViewerPresentation(
      originID: originID, diagram: diagram, resolveMarkdown: resolveMarkdown, initialShowingSource: showingSource)
  }

  func dismiss() {
    guard let current = presented else { return }
    pendingOriginID = current.originID
    presented = nil
  }

  /// Called from `.fullScreenCover`'s `onDismiss` once the modal has left the screen so VoiceOver focus snaps cleanly
  /// back to the originating diagram's expand control.
  func handleCoverDismissed() {
    guard let origin = pendingOriginID else { return }
    pendingOriginID = nil
    scheduleFocusReturn(for: origin)
  }

  func consumeFocusRequest(_ request: FocusRequest) {
    if focusRequest == request {
      focusRequest = nil
    }
  }

  private func scheduleFocusReturn(for originID: String) {
    generation &+= 1
    focusRequest = FocusRequest(targetID: originID, generation: generation)
  }
}

extension EnvironmentValues {
  @Entry var mermaidViewer: MermaidViewerCoordinator?
}

/// Holds weak references to a diagram's Expand `UIButton` candidates (such as across `ViewThatFits` branches) so
/// VoiceOver `.screenChanged` focus restoration always receives the mounted, accessible `UIButton` element rather than
/// an unmounted layout candidate or an empty non-accessible view.
@MainActor
final class MermaidAnchorBox {
  private struct WeakButton {
    weak var button: UIButton?
  }

  private var buttons: [WeakButton] = []

  func register(_ button: UIButton) {
    buttons.removeAll { $0.button == nil || $0.button === button }
    buttons.append(WeakButton(button: button))
  }

  var accessibilityTarget: UIButton? {
    buttons.removeAll { $0.button == nil }
    return buttons.last(where: {
      guard let button = $0.button else { return false }
      return button.window != nil && !button.isHidden && button.isAccessibilityElement
    })?.button
  }
}

/// Native `UIButton` representable for the inline diagram Expand control so VoiceOver focus restoration via
/// `UIAccessibility.post(notification: .screenChanged, argument:)` always lands on a real accessibility element.
struct MermaidExpandButton: UIViewRepresentable {
  let title: String
  let accessibilityLabel: String
  let accessibilityHint: String
  let box: MermaidAnchorBox
  let action: @MainActor () -> Void

  final class Coordinator {
    var action: @MainActor () -> Void

    init(action: @escaping @MainActor () -> Void) {
      self.action = action
    }

    @MainActor @objc func tapped() {
      action()
    }
  }

  func makeCoordinator() -> Coordinator {
    Coordinator(action: action)
  }

  func makeUIView(context: Context) -> UIButton {
    let button = UIButton(type: .system)
    button.addTarget(context.coordinator, action: #selector(Coordinator.tapped), for: .touchUpInside)
    button.isAccessibilityElement = true
    button.accessibilityIdentifier = "mermaid.expand"
    button.accessibilityTraits = .button
    button.setContentHuggingPriority(.required, for: .horizontal)
    button.setContentHuggingPriority(.required, for: .vertical)
    button.setContentCompressionResistancePriority(.required, for: .horizontal)
    configure(button)
    box.register(button)
    return button
  }

  func updateUIView(_ uiView: UIButton, context: Context) {
    context.coordinator.action = action
    configure(uiView)
    box.register(uiView)
  }

  func sizeThatFits(_ proposal: ProposedViewSize, uiView: UIButton, context: Context) -> CGSize? {
    uiView.sizeThatFits(
      CGSize(
        width: proposal.width ?? .greatestFiniteMagnitude,
        height: proposal.height ?? .greatestFiniteMagnitude))
  }

  private func configure(_ button: UIButton) {
    var config = UIButton.Configuration.plain()
    config.contentInsets = NSDirectionalEdgeInsets(top: 2, leading: 2, bottom: 2, trailing: 2)
    config.imagePadding = 4
    let base = UIFont.preferredFont(forTextStyle: .caption1)
    let font = UIFont.systemFont(ofSize: base.pointSize, weight: .medium)
    var attributed = AttributedString(title)
    attributed.font = font
    config.attributedTitle = attributed
    config.image = UIImage(
      systemName: "arrow.up.left.and.arrow.down.right",
      withConfiguration: UIImage.SymbolConfiguration(font: font))
    button.configuration = config
    button.accessibilityLabel = accessibilityLabel
    button.accessibilityHint = accessibilityHint
  }
}

/// Cache key for prepared vector PDF + raster fallback artwork so drag/pinch frames never re-render Mermaid artwork.
private struct MermaidViewerArtworkKey: Equatable {
  let source: String
  let colorScheme: ColorScheme
  let contrast: ColorSchemeContrast
  let dynamicTypeSize: DynamicTypeSize
}

/// Vector PDF page + raster fallback prepared once per theme/Dynamic Type for crisp rendering at up to 800% zoom.
private struct MermaidViewerArtwork {
  let pdfPage: CGPDFPage?
  let image: UIImage?
  let contentSize: CGSize
  let altText: String
}

/// Full-screen expanded Mermaid viewer with vector pan/zoom/fit/reset, accessible touch controls, source toggle,
/// source/image/Markdown copying, native SVG/PNG sharing with cancellation handling, and rotation adaptation.
struct MermaidViewerScreen: View {
  let presentation: MermaidViewerPresentation
  let onClose: () -> Void

  @State private var showingSource: Bool
  @State private var viewport: MermaidViewport
  @State private var dragTranslation: CGSize = .zero
  @State private var pinchScale: CGFloat = 1.0
  @State private var actionSession = MermaidActionSession()
  @State private var cachedArtwork: MermaidViewerArtwork?
  @State private var cachedArtworkKey: MermaidViewerArtworkKey?

  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.colorSchemeContrast) private var colorSchemeContrast
  @Environment(\.dynamicTypeSize) private var dynamicTypeSize
  @Environment(\.mermaidActions) private var actions
  @Environment(\.mermaidStatusStands) private var statusStands

  init(presentation: MermaidViewerPresentation, onClose: @escaping () -> Void) {
    self.presentation = presentation
    self.onClose = onClose
    _showingSource = State(initialValue: presentation.initialShowingSource)
    _viewport = State(initialValue: MermaidViewport(contentSize: CGSize(width: 320, height: 240)))
  }

  private var diagram: ShamanCore.MermaidDiagram { presentation.diagram }

  private var currentArtworkKey: MermaidViewerArtworkKey {
    MermaidViewerArtworkKey(
      source: diagram.source, colorScheme: colorScheme, contrast: colorSchemeContrast, dynamicTypeSize: dynamicTypeSize)
  }

  private var resolvedArtwork: MermaidViewerArtwork {
    if cachedArtworkKey == currentArtworkKey, let cachedArtwork {
      return cachedArtwork
    }
    return buildArtwork()
  }

  var body: some View {
    let words = mermaidWords()
    let artwork = resolvedArtwork

    NavigationStack {
      VStack(spacing: 0) {
        if let statusMessage = actionSession.statusMessage {
          statusBanner(statusMessage)
        }
        Group {
          if showingSource {
            sourceBody
          } else {
            canvasBody(artwork: artwork, words: words)
          }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        if !showingSource {
          Divider()
          controlBar(words: words)
        }
      }
      .background(Color(.systemBackground))
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .topBarLeading) {
          Button {
            onClose()
          } label: {
            Label(words.backToMessage, systemImage: "chevron.backward")
              .labelStyle(.titleAndIcon)
          }
          .keyboardShortcut(.escape, modifiers: [])
          .accessibilityLabel(Text(verbatim: words.backToMessage))
          .accessibilityIdentifier("mermaid.viewer.close")
        }
        ToolbarItem(placement: .principal) {
          Text(verbatim: showingSource ? diagram.sourceHeading : diagram.accessibleName)
            .font(.subheadline.weight(.semibold))
            .lineLimit(1)
            .truncationMode(.tail)
            .accessibilityIdentifier("mermaid.viewer.title")
        }
        ToolbarItemGroup(placement: .topBarTrailing) {
          Button {
            showingSource.toggle()
          } label: {
            Text(verbatim: showingSource ? words.showDiagram : words.showSource)
              .font(.subheadline.weight(.medium))
          }
          .accessibilityIdentifier("mermaid.viewer.toggle")
          .accessibilityHint(Text(verbatim: showingSource ? words.showDiagramHint : words.showSourceHint))

          actionsMenu(words: words)
        }
      }
      .onAppear {
        refreshArtworkCache()
      }
      .onChange(of: currentArtworkKey) { _, _ in
        refreshArtworkCache()
      }
      .onDisappear {
        actionSession.cancel()
      }
      .sheet(item: Bindable(actionSession).preparedShare) { prepared in
        MermaidShareSheet(prepared: prepared) { outcome in
          actionSession.preparedShare = nil
          actionSession.handleShareOutcome(
            outcome, format: prepared.payload.format, words: words, statusStands: statusStands)
        }
      }
    }
    .accessibilityIdentifier("mermaid.viewer")
  }

  private func refreshArtworkCache() {
    let key = currentArtworkKey
    guard cachedArtworkKey != key || cachedArtwork == nil else { return }
    let built = buildArtwork()
    cachedArtwork = built
    cachedArtworkKey = key
    viewport.updateContentSize(built.contentSize)
  }

  private func statusBanner(_ message: String) -> some View {
    Text(verbatim: message)
      .font(.caption.weight(.medium))
      .foregroundStyle(.primary)
      .padding(.horizontal, 12)
      .padding(.vertical, 6)
      .frame(maxWidth: .infinity)
      .background(Color(.secondarySystemBackground))
      .accessibilityIdentifier("mermaid.viewer.status")
  }

  private var sourceBody: some View {
    ScrollView([.horizontal, .vertical]) {
      Text(MermaidSourceStyler.attributedString(for: diagram, colorScheme: colorScheme))
        .font(.footnote.monospaced())
        .fixedSize(horizontal: true, vertical: true)
        .textSelection(.enabled)
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
    .background(Color(.secondarySystemBackground))
    .accessibilityIdentifier("mermaid.viewer.source")
  }

  private func canvasBody(artwork: MermaidViewerArtwork, words: MermaidWords) -> some View {
    let live = viewport.preview(pinchScale: pinchScale, dragTranslation: dragTranslation)
    let zoom = live.zoom
    let offset = live.offset
    let offsetX = Int32(offset.width.rounded())
    let offsetY = Int32(offset.height.rounded())
    let zoomPct = Int32((zoom * 100).rounded())
    let canvasValue = mermaidViewportDescription(
      zoomPercent: zoomPct, offsetX: offsetX, offsetY: offsetY, altText: artwork.altText)

    return GeometryReader { proxy in
      ZStack {
        Color(.secondarySystemBackground)
        Canvas { context, size in
          drawArtwork(artwork, in: context, viewportSize: size, zoom: zoom, offset: offset)
        }
      }
      .contentShape(Rectangle())
      .gesture(panGesture)
      .simultaneousGesture(magnifyGesture)
      .onTapGesture(count: 2) {
        if viewport.isFitted {
          viewport.reset()
          if abs(viewport.zoom - viewport.fitScale) < 0.05 {
            viewport.setZoom(2.0)
          }
        } else {
          viewport.fit()
        }
      }
      .onAppear {
        viewport.resizeViewport(to: proxy.size)
      }
      .onChange(of: proxy.size) { _, newSize in
        viewport.resizeViewport(to: newSize)
      }
    }
    .accessibilityElement(children: .ignore)
    .accessibilityLabel(Text(verbatim: diagram.accessibleName))
    .accessibilityValue(Text(verbatim: canvasValue))
    .accessibilityHint(Text(verbatim: words.viewerHint))
    .accessibilityIdentifier("mermaid.viewer.canvas")
    .accessibilityAction(named: Text(verbatim: words.panLeft)) { viewport.panLeft() }
    .accessibilityAction(named: Text(verbatim: words.panRight)) { viewport.panRight() }
    .accessibilityAction(named: Text(verbatim: words.panUp)) { viewport.panUp() }
    .accessibilityAction(named: Text(verbatim: words.panDown)) { viewport.panDown() }
    .accessibilityAction(named: Text(verbatim: words.zoomIn)) { viewport.zoomIn() }
    .accessibilityAction(named: Text(verbatim: words.zoomOut)) { viewport.zoomOut() }
    .accessibilityAction(named: Text(verbatim: words.fit)) { viewport.fit() }
    .accessibilityAction(named: Text(verbatim: words.reset)) { viewport.reset() }
  }

  private var panGesture: some Gesture {
    DragGesture(minimumDistance: 4)
      .onChanged { value in
        dragTranslation = value.translation
      }
      .onEnded { value in
        viewport.pan(by: value.translation)
        dragTranslation = .zero
      }
  }

  private var magnifyGesture: some Gesture {
    MagnifyGesture()
      .onChanged { value in
        pinchScale = value.magnification
      }
      .onEnded { value in
        viewport.setZoom(viewport.zoom * value.magnification)
        pinchScale = 1.0
      }
  }

  private func controlBar(words: MermaidWords) -> some View {
    ScrollView(.horizontal, showsIndicators: false) {
      HStack(spacing: 10) {
        Button {
          viewport.zoomOut()
        } label: {
          Image(systemName: "minus.magnifyingglass")
            .frame(minWidth: 36, minHeight: 36)
        }
        .buttonStyle(.bordered)
        .disabled(!viewport.canZoomOut)
        .accessibilityLabel(Text(verbatim: words.zoomOut))
        .accessibilityIdentifier("mermaid.viewer.zoomOut")

        Text(verbatim: mermaidZoomPercent(zoomPercent: Int32(viewport.zoomPercent)))
          .font(.subheadline.monospacedDigit().weight(.medium))
          .frame(minWidth: 52)
          .accessibilityIdentifier("mermaid.viewer.zoomLevel")

        Button {
          viewport.zoomIn()
        } label: {
          Image(systemName: "plus.magnifyingglass")
            .frame(minWidth: 36, minHeight: 36)
        }
        .buttonStyle(.bordered)
        .disabled(!viewport.canZoomIn)
        .accessibilityLabel(Text(verbatim: words.zoomIn))
        .accessibilityIdentifier("mermaid.viewer.zoomIn")

        Divider()
          .frame(height: 24)

        Button {
          viewport.fit()
        } label: {
          Text(verbatim: words.fit)
            .font(.subheadline.weight(.medium))
            .frame(minHeight: 32)
        }
        .buttonStyle(.bordered)
        .accessibilityIdentifier("mermaid.viewer.fit")

        Button {
          viewport.reset()
        } label: {
          Text(verbatim: words.reset)
            .font(.subheadline.weight(.medium))
            .frame(minHeight: 32)
        }
        .buttonStyle(.bordered)
        .accessibilityIdentifier("mermaid.viewer.reset")
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 8)
      .frame(minWidth: 0, maxWidth: .infinity)
    }
    .background(Color(.systemBackground))
  }

  private func actionsMenu(words: MermaidWords) -> some View {
    Menu {
      Button {
        actionSession.copySource(diagram, actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.copySource, systemImage: "doc.on.doc")
      }
      .accessibilityIdentifier("mermaid.viewer.copySource")

      Button {
        actionSession.copyImage(
          for: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast, dynamicTypeSize: dynamicTypeSize,
          actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.copyImage, systemImage: "photo.on.rectangle")
      }
      .accessibilityIdentifier("mermaid.viewer.copyImage")

      if presentation.resolveMarkdown() != nil {
        Button {
          if let latest = presentation.resolveMarkdown() {
            actionSession.copyMarkdown(latest, actions: actions, words: words, statusStands: statusStands)
          }
        } label: {
          Label(words.copyMarkdown, systemImage: "doc.text")
        }
        .accessibilityIdentifier("mermaid.viewer.copyMarkdown")
      }

      Divider()

      Button {
        actionSession.share(
          format: .svg, diagram: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast,
          dynamicTypeSize: dynamicTypeSize, actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.shareSvg, systemImage: "square.and.arrow.up")
      }
      .accessibilityIdentifier("mermaid.viewer.shareSVG")

      Button {
        actionSession.share(
          format: .png, diagram: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast,
          dynamicTypeSize: dynamicTypeSize, actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.sharePng, systemImage: "photo")
      }
      .accessibilityIdentifier("mermaid.viewer.sharePNG")
    } label: {
      Image(systemName: "square.and.arrow.up")
    }
    .accessibilityLabel(Text(verbatim: words.moreActions))
    .accessibilityIdentifier("mermaid.viewer.actions")
  }

  private func buildArtwork() -> MermaidViewerArtwork {
    let resolvedTheme = MermaidRenderEngine.theme(colorScheme: colorScheme, contrast: colorSchemeContrast)
    let resolvedSpacing = MermaidRenderEngine.spacing(for: dynamicTypeSize)
    var pdfPage: CGPDFPage?
    if let pdfData = MermaidRenderer.pdfData(
      source: diagram.source, theme: resolvedTheme, spacing: resolvedSpacing),
      let provider = CGDataProvider(data: pdfData as CFData),
      let document = CGPDFDocument(provider),
      let page = document.page(at: 1)
    {
      pdfPage = page
    }

    var fallbackImage: UIImage?
    var altText = diagram.accessibleName
    if case .rendered(let image, let described, _) = MermaidRenderEngine.render(
      diagram: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast, dynamicTypeSize: dynamicTypeSize)
    {
      fallbackImage = image
      altText = described
    }

    let contentSize: CGSize
    if let pdfPage {
      let box = pdfPage.getBoxRect(.mediaBox)
      contentSize =
        box.size.width > 0 && box.size.height > 0 ? box.size : (fallbackImage?.size ?? CGSize(width: 320, height: 240))
    } else if let fallbackImage {
      contentSize = fallbackImage.size
    } else {
      contentSize = CGSize(width: 320, height: 240)
    }

    return MermaidViewerArtwork(
      pdfPage: pdfPage, image: fallbackImage, contentSize: contentSize, altText: altText)
  }

  private func drawArtwork(
    _ artwork: MermaidViewerArtwork, in context: GraphicsContext, viewportSize: CGSize, zoom: CGFloat, offset: CGSize
  ) {
    let scaledWidth = artwork.contentSize.width * zoom
    let scaledHeight = artwork.contentSize.height * zoom
    let originX = viewportSize.width / 2 + offset.width - scaledWidth / 2
    let originY = viewportSize.height / 2 + offset.height - scaledHeight / 2

    if let page = artwork.pdfPage {
      let box = page.getBoxRect(.mediaBox)
      context.withCGContext { cgContext in
        cgContext.saveGState()
        cgContext.interpolationQuality = .high
        cgContext.translateBy(x: originX, y: originY + scaledHeight)
        cgContext.scaleBy(x: scaledWidth / max(box.width, 1), y: -scaledHeight / max(box.height, 1))
        cgContext.translateBy(x: -box.origin.x, y: -box.origin.y)
        cgContext.drawPDFPage(page)
        cgContext.restoreGState()
      }
      return
    }

    if let image = artwork.image {
      let rect = CGRect(x: originX, y: originY, width: scaledWidth, height: scaledHeight)
      context.draw(Image(uiImage: image), in: rect)
    }
  }
}
