import MermaidLayout
import MermaidRender
import ShamanCore
import SwiftUI
import Textual
import UIKit

/// Applies semantic colors to the Mermaid syntax tokens produced by `ShamanCore`.
enum MermaidSourceStyler {
  static func attributedString(for diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme) -> AttributedString {
    let source = diagram.source
    var attributed = AttributedString(source)
    let utf8 = source.utf8
    let byteCount = utf8.count
    for token in diagram.tokens {
      let start = Int(token.start)
      let end = Int(token.end)
      guard start >= 0, end > start, end <= byteCount else { continue }
      let utf8Start = utf8.index(utf8.startIndex, offsetBy: start)
      let utf8End = utf8.index(utf8.startIndex, offsetBy: end)
      guard let rangeStart = AttributedString.Index(utf8Start, within: attributed),
        let rangeEnd = AttributedString.Index(utf8End, within: attributed),
        rangeStart < rangeEnd
      else { continue }
      attributed[rangeStart..<rangeEnd].foregroundColor = color(for: token.kind, colorScheme: colorScheme)
    }
    return attributed
  }

  private static func color(for kind: MermaidTokenKind, colorScheme: ColorScheme) -> Color {
    let isDark = colorScheme == .dark
    switch kind {
    case .comment:
      return .secondary
    case .string:
      return isDark ? Color(red: 0.56, green: 0.85, blue: 0.60) : Color(red: 0.10, green: 0.48, blue: 0.22)
    case .operator:
      return isDark ? Color(red: 0.47, green: 0.78, blue: 0.98) : Color(red: 0.05, green: 0.42, blue: 0.68)
    case .number:
      return isDark ? Color(red: 0.95, green: 0.72, blue: 0.42) : Color(red: 0.68, green: 0.36, blue: 0.05)
    case .type:
      return isDark ? Color(red: 0.76, green: 0.63, blue: 0.98) : Color(red: 0.42, green: 0.22, blue: 0.68)
    case .keyword:
      return isDark ? Color(red: 0.54, green: 0.74, blue: 0.99) : Color(red: 0.09, green: 0.34, blue: 0.74)
    case .punctuation:
      return .secondary
    }
  }
}

/// Pure theme, Dynamic Type spacing, layout sizing, and MermaidKit rendering bridge.
enum MermaidRenderEngine {
  /// Maximum unscaled layout dimension accepted before MermaidKit's 4000pt raster cap would shrink labels past
  /// legibility.
  static let maxCanvasDimension: CGFloat = 4000

  /// Result of attempting to render a prepared `MermaidDiagram`.
  enum Outcome {
    case rendered(image: UIImage, altText: String, hasNotes: Bool)
    case fallback(reason: String)
  }

  /// Text scale multiplier matching iOS Dynamic Type body text sizes over the 17pt default.
  static func textScale(for size: DynamicTypeSize) -> CGFloat {
    let body: CGFloat =
      switch size {
      case .xSmall: 14
      case .small: 15
      case .medium: 16
      case .large: 17
      case .xLarge: 19
      case .xxLarge: 21
      case .xxxLarge: 23
      case .accessibility1: 28
      case .accessibility2: 33
      case .accessibility3: 40
      case .accessibility4: 47
      case .accessibility5: 53
      @unknown default: 17
      }
    return body / 17
  }

  /// `DiagramSpacing` tuned for the current Dynamic Type size.
  static func spacing(for dynamicTypeSize: DynamicTypeSize) -> DiagramSpacing {
    DiagramSpacing(scale: 1, textScale: textScale(for: dynamicTypeSize))
  }

  /// Native iOS `DiagramTheme` resolved explicitly for light or dark appearance and contrast setting so MermaidKit's
  /// internal cache keys never collide across appearances.
  @MainActor
  static func theme(colorScheme: ColorScheme, contrast: ColorSchemeContrast = .standard) -> DiagramTheme {
    let isDark = colorScheme == .dark
    let traits = UITraitCollection { mutable in
      mutable.userInterfaceStyle = isDark ? .dark : .light
      mutable.accessibilityContrast = contrast == .increased ? .high : .normal
    }
    let ink = UIColor.label.resolvedColor(with: traits)
    let secondary = UIColor.secondaryLabel.resolvedColor(with: traits)
    let tertiary = UIColor.tertiaryLabel.resolvedColor(with: traits)
    let canvas = UIColor.secondarySystemBackground.resolvedColor(with: traits)
    let accent = UIColor.systemBlue.resolvedColor(with: traits)
    let hairline = UIColor.separator.resolvedColor(with: traits)
    return DiagramTheme(
      ink: ink,
      secondaryTextColor: secondary,
      tertiaryTextColor: tertiary,
      canvas: canvas,
      accent: accent,
      hairline: hairline,
      prefersDark: isDark)
  }

  /// Computes the on-screen size for a diagram of `naturalSize` inside a container of `availableWidth`: never scales
  /// up beyond natural size, scales down to fit narrow screens cleanly, and stops at a readable scale floor so wide
  /// diagrams or large Dynamic Type sizes scroll horizontally rather than shrinking labels past legibility.
  static func displaySize(naturalSize: CGSize, availableWidth: CGFloat, dynamicTypeSize: DynamicTypeSize) -> CGSize {
    guard naturalSize.width > 0, naturalSize.height > 0 else {
      return CGSize(width: max(availableWidth, 1), height: 1)
    }
    guard availableWidth > 0 else {
      return naturalSize
    }
    let minScale: CGFloat = dynamicTypeSize.isAccessibilitySize ? 0.85 : 0.65
    let fitScale = availableWidth / naturalSize.width
    let scale = min(1.0, max(minScale, fitScale))
    return CGSize(width: (naturalSize.width * scale).rounded(.up), height: (naturalSize.height * scale).rounded(.up))
  }

  /// Renders a core-prepared `MermaidDiagram`, returning either a native image with MermaidKit alt text or a
  /// core-authored fallback reason.
  @MainActor
  static func render(
    diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme, contrast: ColorSchemeContrast = .standard,
    dynamicTypeSize: DynamicTypeSize = .large
  ) -> Outcome {
    let words = mermaidWords()
    if let coreReason = diagram.fallbackReason {
      return .fallback(reason: coreReason)
    }

    let source = diagram.source
    let diagnostics = MermaidParser.diagnose(source)
    guard let parsed = MermaidParser.parse(source) else {
      return .fallback(reason: fallbackReason(for: diagram, diagnostics: diagnostics, words: words))
    }

    let resolvedTheme = theme(colorScheme: colorScheme, contrast: contrast)
    let resolvedSpacing = spacing(for: dynamicTypeSize)
    guard let scene = MermaidRenderer.renderScene(source: source, theme: resolvedTheme, spacing: resolvedSpacing),
      !scene.elements.isEmpty, scene.size.width > 1, scene.size.height > 1
    else {
      return .fallback(reason: words.noDrawableItems)
    }
    if max(scene.size.width, scene.size.height) > maxCanvasDimension {
      return .fallback(reason: words.tooLarge)
    }

    guard let image = MermaidRenderer.image(source: source, theme: resolvedTheme, spacing: resolvedSpacing),
      image.size.width > 0, image.size.height > 0
    else {
      return .fallback(reason: words.couldNotRender)
    }

    let kitMeta = MermaidParser.metadata(in: source)
    let altText = MermaidAltText.describe(parsed, metadata: kitMeta)
    let hasNotes = diagnostics.contains { $0.severity == .note }
    return .rendered(image: image, altText: altText, hasNotes: hasNotes)
  }

  private static func fallbackReason(
    for diagram: ShamanCore.MermaidDiagram, diagnostics: [ParseDiagnostic], words: MermaidWords
  ) -> String {
    guard let firstError = diagnostics.first(where: { $0.severity == .error }) else {
      return words.couldNotRender
    }
    let message = firstError.message
    if message.contains("source is empty") || message.contains("only comments") {
      return words.emptySource
    }
    if message.contains("maxTextSize") || message.contains("maxEdges") {
      return words.tooLarge
    }
    if message.contains("unknown diagram type") {
      return mermaidUnsupportedReason(header: diagram.headerToken ?? "")
    }
    if message.contains("no usable content") {
      return words.noDrawableItems
    }
    if let line = firstError.line, line > 0 {
      return mermaidParseErrorOnLine(line: UInt32(line))
    }
    return words.couldNotParse
  }
}

/// Holds per-diagram drawing/source toggle state for a session so switching one diagram does not affect others and
/// survives cell reuse inside `ConversationList`.
@MainActor @Observable
final class MermaidToggleStore {
  private(set) var showingSource: Set<String> = []

  func isShowingSource(_ id: String) -> Bool {
    showingSource.contains(id)
  }

  func toggle(_ id: String) {
    if showingSource.contains(id) {
      showingSource.remove(id)
    } else {
      showingSource.insert(id)
    }
  }
}

/// Renders one completed Mermaid fenced code block natively, with light/dark adaptation, Dynamic Type scaling,
/// narrow-width responsiveness, VoiceOver narration, per-diagram source toggling, full-screen viewer expansion,
/// source/image/Markdown copying, native SVG/PNG sharing, and readable source fallback.
struct MermaidDiagramBlock: View {
  let diagram: ShamanCore.MermaidDiagram
  let diagramID: String
  /// Live lookup returning the latest original Markdown for Copy Markdown (keeping original Mermaid fences intact),
  /// evaluated on tap rather than captured at draw time.
  var resolveMarkdown: (@MainActor () -> String?)?
  var toggles: MermaidToggleStore?

  @State private var localShowingSource = false
  @State private var localCoordinator = MermaidViewerCoordinator()
  @State private var actionSession = MermaidActionSession()
  @State private var expandAnchor = MermaidAnchorBox()
  @AccessibilityFocusState private var expandFocused: Bool

  @Environment(\.colorScheme) private var colorScheme
  @Environment(\.colorSchemeContrast) private var colorSchemeContrast
  @Environment(\.dynamicTypeSize) private var dynamicTypeSize
  @Environment(\.mermaidViewer) private var environmentCoordinator
  @Environment(\.mermaidActions) private var actions
  @Environment(\.mermaidStatusStands) private var statusStands

  private var activeCoordinator: MermaidViewerCoordinator {
    environmentCoordinator ?? localCoordinator
  }

  private var showingSource: Bool {
    toggles?.isShowingSource(diagramID) ?? localShowingSource
  }

  private func toggleSource() {
    if let toggles {
      toggles.toggle(diagramID)
    } else {
      localShowingSource.toggle()
    }
  }

  private func openViewer() {
    let lookup = resolveMarkdown
    activeCoordinator.open(
      originID: diagramID, diagram: diagram, resolveMarkdown: { lookup?() }, showingSource: showingSource)
  }

  var body: some View {
    let words = mermaidWords()
    let outcome = MermaidRenderEngine.render(
      diagram: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast, dynamicTypeSize: dynamicTypeSize)
    let isRendered: Bool =
      switch outcome {
      case .rendered: true
      case .fallback: false
      }

    VStack(alignment: .leading, spacing: 8) {
      header(isRendered: isRendered, words: words)
        .contextMenu {
          diagramContextMenu(isRendered: isRendered, words: words)
        }
      if let statusMessage = actionSession.statusMessage {
        Text(verbatim: statusMessage)
          .font(.caption2.weight(.medium))
          .foregroundStyle(.secondary)
          .accessibilityIdentifier("mermaid.status")
      }
      switch outcome {
      case .rendered(let image, let altText, let hasNotes):
        if showingSource {
          sourceView
        } else {
          MermaidImageCanvas(
            image: image,
            dynamicTypeSize: dynamicTypeSize,
            accessibleName: diagram.accessibleName,
            altText: altText,
            expandLabel: words.expand,
            onExpand: openViewer
          )
          .contextMenu {
            diagramContextMenu(isRendered: true, words: words)
          }
          if hasNotes {
            Text(verbatim: words.partialNote)
              .font(.caption2)
              .foregroundStyle(.secondary)
              .accessibilityIdentifier("mermaid.partialNote")
          }
        }
      case .fallback(let reason):
        Label {
          Text(verbatim: reason)
        } icon: {
          Image(systemName: "exclamationmark.triangle")
            .accessibilityHidden(true)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier("mermaid.reason")
        sourceView
      }
    }
    .padding(10)
    .frame(maxWidth: .infinity, alignment: .leading)
    .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 12))
    .overlay {
      RoundedRectangle(cornerRadius: 12)
        .strokeBorder(Color(.separator).opacity(0.35), lineWidth: 1)
    }
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("mermaid.diagram")
    .onChange(of: activeCoordinator.focusRequest) { _, request in
      guard let request, request.targetID == diagramID else { return }
      activeCoordinator.consumeFocusRequest(request)
      Task { @MainActor in
        await Task.yield()
        expandFocused = true
        let target = expandAnchor.accessibilityTarget
        if let target {
          UIAccessibility.post(notification: .screenChanged, argument: target)
        }
        actions.restoreFocus?(diagramID, target)
      }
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
    .fullScreenCover(
      item: Binding(
        get: { environmentCoordinator == nil ? localCoordinator.presented : nil },
        set: { value in
          if value == nil {
            localCoordinator.dismiss()
          }
        }),
      onDismiss: localCoordinator.handleCoverDismissed
    ) { presentation in
      MermaidViewerScreen(presentation: presentation) {
        localCoordinator.dismiss()
      }
      .environment(\.mermaidActions, actions)
      .environment(\.mermaidStatusStands, statusStands)
    }
  }

  @ViewBuilder
  private func diagramContextMenu(isRendered: Bool, words: MermaidWords) -> some View {
    if isRendered {
      Button {
        openViewer()
      } label: {
        Label(words.expand, systemImage: "arrow.up.left.and.arrow.down.right")
      }
      Button {
        toggleSource()
      } label: {
        Label(
          showingSource ? words.showDiagram : words.showSource, systemImage: "chevron.left.forwardslash.chevron.right")
      }
      Divider()
    }
    actionMenuButtons(isRendered: isRendered, words: words)
  }

  private func header(isRendered: Bool, words: MermaidWords) -> some View {
    ViewThatFits(in: .horizontal) {
      HStack(alignment: .firstTextBaseline, spacing: 8) {
        headerTitle(diagram.accessibleName)
        Spacer(minLength: 8)
        headerControls(isRendered: isRendered, words: words)
      }
      VStack(alignment: .leading, spacing: 6) {
        headerTitle(diagram.accessibleName)
        headerControls(isRendered: isRendered, words: words)
      }
    }
  }

  private func headerTitle(_ title: String) -> some View {
    Text(verbatim: title)
      .font(.caption.weight(.medium))
      .foregroundStyle(.secondary)
      .lineLimit(2)
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier("mermaid.title")
  }

  private func headerControls(isRendered: Bool, words: MermaidWords) -> some View {
    HStack(alignment: .center, spacing: 10) {
      if isRendered {
        expandButton(words: words)
        toggleButton(words: words)
      }
      actionsMenu(isRendered: isRendered, words: words)
    }
  }

  private func expandButton(words: MermaidWords) -> some View {
    MermaidExpandButton(
      title: words.expand,
      accessibilityLabel: diagram.expandLabel,
      accessibilityHint: words.expandHint,
      box: expandAnchor,
      action: openViewer
    )
    .accessibilityFocused($expandFocused)
  }

  private func toggleButton(words: MermaidWords) -> some View {
    Button {
      toggleSource()
    } label: {
      Text(verbatim: showingSource ? words.showDiagram : words.showSource)
        .font(.caption.weight(.medium))
    }
    .buttonStyle(.borderless)
    .accessibilityIdentifier("mermaid.toggle")
    .accessibilityHint(Text(verbatim: showingSource ? words.showDiagramHint : words.showSourceHint))
  }

  private func actionsMenu(isRendered: Bool, words: MermaidWords) -> some View {
    Menu {
      actionMenuButtons(isRendered: isRendered, words: words)
    } label: {
      Image(systemName: "ellipsis.circle")
        .font(.callout)
        .frame(minWidth: 28, minHeight: 28)
    }
    .accessibilityLabel(Text(verbatim: diagram.moreActionsLabel))
    .accessibilityIdentifier("mermaid.actions")
  }

  @ViewBuilder
  private func actionMenuButtons(isRendered: Bool, words: MermaidWords) -> some View {
    Button {
      actionSession.copySource(diagram, actions: actions, words: words, statusStands: statusStands)
    } label: {
      Label(words.copySource, systemImage: "doc.on.doc")
    }
    .accessibilityIdentifier("mermaid.copySource")

    if isRendered {
      Button {
        actionSession.copyImage(
          for: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast, dynamicTypeSize: dynamicTypeSize,
          actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.copyImage, systemImage: "photo.on.rectangle")
      }
      .accessibilityIdentifier("mermaid.copyImage")
    }

    if resolveMarkdown?() != nil {
      Button {
        if let latest = resolveMarkdown?() {
          actionSession.copyMarkdown(latest, actions: actions, words: words, statusStands: statusStands)
        }
      } label: {
        Label(words.copyMarkdown, systemImage: "doc.text")
      }
      .accessibilityIdentifier("mermaid.copyMarkdown")
    }

    if isRendered {
      Divider()
      Button {
        actionSession.share(
          format: .svg, diagram: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast,
          dynamicTypeSize: dynamicTypeSize, actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.shareSvg, systemImage: "square.and.arrow.up")
      }
      .accessibilityIdentifier("mermaid.shareSVG")

      Button {
        actionSession.share(
          format: .png, diagram: diagram, colorScheme: colorScheme, contrast: colorSchemeContrast,
          dynamicTypeSize: dynamicTypeSize, actions: actions, words: words, statusStands: statusStands)
      } label: {
        Label(words.sharePng, systemImage: "photo")
      }
      .accessibilityIdentifier("mermaid.sharePNG")
    }
  }

  private var sourceView: some View {
    ScrollView(.horizontal) {
      Text(MermaidSourceStyler.attributedString(for: diagram, colorScheme: colorScheme))
        .font(.footnote.monospaced())
        .fixedSize(horizontal: true, vertical: true)
        .textSelection(.enabled)
        .padding(.vertical, 2)
    }
    .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
    .accessibilityIdentifier("mermaid.source")
  }
}

/// Custom `Layout` sizing a rendered diagram synchronously from the proposed width with no `@State` width feedback
/// loop and no `GeometryReader` collapse inside self-sizing `ConversationList` rows.
private struct MermaidCanvasLayout: Layout {
  let naturalSize: CGSize
  let dynamicTypeSize: DynamicTypeSize

  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
    let available = proposal.width ?? naturalSize.width
    let display = MermaidRenderEngine.displaySize(
      naturalSize: naturalSize, availableWidth: available, dynamicTypeSize: dynamicTypeSize)
    return CGSize(width: available, height: display.height)
  }

  func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
    guard let subview = subviews.first else { return }
    let display = MermaidRenderEngine.displaySize(
      naturalSize: naturalSize, availableWidth: bounds.width, dynamicTypeSize: dynamicTypeSize)
    subview.place(
      at: CGPoint(x: bounds.minX, y: bounds.minY),
      proposal: ProposedViewSize(width: bounds.width, height: display.height))
  }
}

private struct MermaidImageCanvas: View {
  let image: UIImage
  let dynamicTypeSize: DynamicTypeSize
  let accessibleName: String
  let altText: String
  let expandLabel: String
  let onExpand: () -> Void

  var body: some View {
    MermaidCanvasLayout(naturalSize: image.size, dynamicTypeSize: dynamicTypeSize) {
      ScrollView(.horizontal) {
        Image(uiImage: image)
          .resizable()
          .interpolation(.high)
          .aspectRatio(contentMode: .fit)
          .containerRelativeFrame(.horizontal) { containerWidth, _ in
            MermaidRenderEngine.displaySize(
              naturalSize: image.size, availableWidth: containerWidth, dynamicTypeSize: dynamicTypeSize
            ).width
          }
          .contentShape(Rectangle())
          .onTapGesture { onExpand() }
          .accessibilityLabel(Text(verbatim: accessibleName))
          .accessibilityValue(Text(verbatim: altText))
          .accessibilityAddTraits(.isImage)
          .accessibilityAction(named: Text(verbatim: expandLabel)) { onExpand() }
          .accessibilityIdentifier("mermaid.image")
      }
      .scrollBounceBehavior(.basedOnSize, axes: .horizontal)
    }
  }
}

/// Renders an agent Message's core-cut `AgentBlock`s inside Turn work so Conversation and Turn work share identical
/// Markdown block cutting, reference-link preservation, Mermaid rendering, and toggle IDs, while keeping Turn work's
/// `.subheadline` typography and block spacing.
struct WorkAgentBlocksView: View {
  let blocks: [AgentBlock]
  var resolveMarkdown: (@MainActor () -> String?)?
  var scopeID: String?
  var toggles: MermaidToggleStore?
  var onOpenVisual: (@MainActor (String) -> Void)?
  @ScaledMetric(relativeTo: .subheadline) private var em: CGFloat = 15

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      ForEach(Array(blocks.enumerated()), id: \.element.id) { index, block in
        if index > 0 {
          let previous = blocks[index - 1]
          let gap =
            BlockMargins(previous.kind, holding: previous.holds)
            .gap(above: BlockMargins(block.kind, holding: block.holds)) * em
          Spacer().frame(height: gap)
        }
        AgentBlockView(
          kind: block.kind,
          markdown: block.markdown,
          model: nil,
          diagram: block.diagram,
          diagramID: scopeID.map { "\($0):\(block.id)" } ?? block.id,
          resolveMarkdown: resolveMarkdown,
          mermaidToggles: toggles,
          onOpenVisual: onOpenVisual)
      }
    }
    .font(.subheadline)
    .frame(maxWidth: .infinity, alignment: .leading)
  }
}
