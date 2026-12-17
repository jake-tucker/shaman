import ShamanCore
import SwiftUI
import Textual

/// One block of what the Agent said, as Markdown across the width: code blocks and tables scroll sideways rather than
/// wrap, and completed Mermaid fences draw natively with a per-diagram switch back to source. Where another Model
/// answered than the one selected, a subdued line above a Message's first block names both.
struct AgentBlockView: View {
  let kind: AgentBlockKind
  let markdown: String
  let model: String?
  var diagram: MermaidDiagram?
  var diagramID: String?
  /// Live lookup returning the latest original Markdown of the enclosing agent Message (keeping original Mermaid
  /// fences intact), evaluated when Copy Markdown is tapped so streamed messages never copy stale partial text.
  var resolveMarkdown: (@MainActor () -> String?)?
  var mermaidToggles: MermaidToggleStore?
  var onOpenVisual: (@MainActor (String) -> Void)?
  @Environment(\.mermaidActions) private var mermaidActions
  @Environment(\.openURL) private var parentOpenURL

  var body: some View {
    let words = mermaidWords()
    VStack(alignment: .leading, spacing: 4) {
      if let model {
        Text(verbatim: model)
          .font(.caption)
          .foregroundStyle(.tertiary)
          .accessibilityIdentifier("session.model")
      }
      if let diagram {
        MermaidDiagramBlock(
          diagram: diagram, diagramID: diagramID ?? diagram.source, resolveMarkdown: resolveMarkdown,
          toggles: mermaidToggles)
      } else {
        StructuredText(markdown: markdown)
          .textual.overflowMode(.scroll)
          .textual.tableStyle(.overflow)
          .frame(maxWidth: .infinity, alignment: .leading)
          .environment(
            \.openURL,
            OpenURLAction { url in
              Self.handleLink(url, onOpenVisual: onOpenVisual, fallback: { parentOpenURL($0) })
              return .handled
            }
          )
          .contextMenu {
            Button {
              mermaidActions.copyText(resolveMarkdown?() ?? markdown)
            } label: {
              Label(words.copyMarkdown, systemImage: "doc.text")
            }
          }
      }
    }
    .accessibilityElement(children: diagram == nil ? .combine : .contain)
    .accessibilityIdentifier("session.agentMessage")
    // A rule alone holds nothing to read.
    .accessibilityHidden(kind == .rule && model == nil)
  }

  /// Resolves `shaman-visual:` links strictly through the Rust core (`VisualId::parse_uri`), rejecting malformed
  /// `shaman-visual:` URIs without passing them to iOS, and forwards all other links to `fallback`.
  @MainActor
  static func handleLink(
    _ url: URL,
    onOpenVisual: (@MainActor (String) -> Void)?,
    fallback: (URL) -> Void
  ) {
    if let visualID = parseVisualUri(uri: url.absoluteString) {
      onOpenVisual?(visualID)
      return
    }
    if url.scheme?.lowercased() == "shaman-visual" {
      return
    }
    fallback(url)
  }
}

/// The margins Textual 0.5.0 gives a block above and below, in ems of the body size, none where it gives none. A block
/// drawn alone gets no margin, so the conversation's list stands each block of a Message below the one above it by the
/// gap the two would have had, which Textual has for itself: `AgentBlockHostedTests` holds these to what it draws.
struct BlockMargins: Equatable {
  private(set) var top: CGFloat?
  private(set) var bottom: CGFloat?

  /// The margins of a block of `kind` holding blocks of the kinds `holds`. A quotation and a list have none of their
  /// own: each edge of theirs is the largest of what they hold, however deep and wherever in them it stands.
  init(_ kind: AgentBlockKind, holding holds: [AgentBlockKind] = []) {
    switch kind {
    case .paragraph: top = 0.8
    case .heading: (top, bottom) = (1.6, 0.8)
    case .code: (top, bottom) = (0.88, 0)
    case .table, .rule: (top, bottom) = (1.6, 1.6)
    case .quotation, .list:
      for held in [.paragraph] + holds.filter({ $0 != .quotation && $0 != .list }) {
        let margins = BlockMargins(held)
        top = Self.larger(top, margins.top)
        bottom = Self.larger(bottom, margins.bottom)
      }
    }
  }

  /// The gap between this block and the one `lower` is of below it: the larger of this one's bottom margin and that
  /// one's top.
  func gap(above lower: BlockMargins) -> CGFloat {
    Self.larger(bottom, lower.top) ?? 0
  }

  private static func larger(_ one: CGFloat?, _ other: CGFloat?) -> CGFloat? {
    [one, other].compactMap(\.self).max()
  }
}

extension ConversationRow {
  /// How far below `upper` this row stands, in ems of the body size, where the two are blocks of one Message; nothing
  /// where they are not, as any two other rows stand the list's own gap apart.
  func gap(below upper: ConversationRow) -> CGFloat? {
    guard case .item(let above) = upper, case .item(let below) = self,
      case .agentBlock(let message, let kind, let holds, _, _, _) = above.kind,
      case .agentBlock(message, let lowerKind, let lowerHolds, _, _, _) = below.kind
    else { return nil }
    return BlockMargins(kind, holding: holds).gap(above: BlockMargins(lowerKind, holding: lowerHolds))
  }
}
