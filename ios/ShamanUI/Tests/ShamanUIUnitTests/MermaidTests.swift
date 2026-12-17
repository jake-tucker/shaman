import CoreGraphics
import Foundation
import MermaidLayout
import MermaidRender
import ShamanCore
import SwiftUI
import Testing
import UIKit
import UniformTypeIdentifiers

@testable import ShamanUI

/// Strips XML tags and collapses whitespace from an SVG string so multi-line `<tspan>` text labels can be matched
/// cleanly against semantic labels from `crates/shaman-client-model/src/mermaid/corpus.rs`.
private func svgPlainText(_ svg: String) -> String {
  var result = ""
  result.reserveCapacity(svg.count / 2)
  var insideTag = false
  for char in svg {
    if char == "<" {
      insideTag = true
      result.append(" ")
    } else if char == ">" {
      insideTag = false
    } else if !insideTag {
      result.append(char)
    }
  }
  return
    result
    .replacingOccurrences(of: "&amp;", with: "&")
    .replacingOccurrences(of: "&lt;", with: "<")
    .replacingOccurrences(of: "&gt;", with: ">")
    .replacingOccurrences(of: "&quot;", with: "\"")
    .replacingOccurrences(of: "&#39;", with: "'")
    .split(whereSeparator: \.isWhitespace)
    .joined(separator: " ")
}

/// Shared Mermaid corpus entry mirrored from `crates/shaman-client-model/src/mermaid/corpus.rs`.
private struct CorpusEntry {
  let id: String
  let expectedKind: String
  let expectedTitle: String?
  let source: String
  let semanticLabels: [String]
}

@Suite struct MermaidCoreAndCuttingTests {
  @Test func topLevelAndNestedMermaidFencesAgreeAcrossConversationAndTurnWork() {
    let markdown = """
      Intro citing [the docs][d].

      ```mermaid
      flowchart TD
        A[Top] --> B[Level]
      ```

      > Quoted citing [the docs][d].
      >
      > ```mermaid
      > flowchart TD
      >   C[Quoted] --> D[End]
      > ```
      >
      > Tail citing [the docs][d].

      1. First step citing [the docs][d]:

         ```mermaid
         flowchart TD
           E[Listed] --> F[Done]
         ```

      2. Second step citing [the docs][d].

      [d]: https://docs.example
      """

    let workBlocks = agentBlocks(message: "msg-42", markdown: markdown)
    let conversationItems = agentMessageItems(message: "msg-42", markdown: markdown, model: nil)

    #expect(conversationItems.count == workBlocks.count)
    #expect(conversationItems.map(\.id) == workBlocks.map(\.id))

    let diagrams = workBlocks.compactMap(\.diagram)
    #expect(diagrams.count == 3)
    #expect(diagrams[0].source == "flowchart TD\n  A[Top] --> B[Level]")
    #expect(diagrams[1].source == "flowchart TD\n  C[Quoted] --> D[End]")
    #expect(diagrams[2].source == "flowchart TD\n  E[Listed] --> F[Done]")

    // Every surrounding prose/quote/list block retains the `[d]` link definition.
    let markdownBlocks = workBlocks.filter { $0.diagram == nil }
    #expect(markdownBlocks.count == 5)
    for block in markdownBlocks {
      #expect(
        block.markdown.contains("[d]: <https://docs.example>"),
        "expected reference link definition preserved in block \(block.id): \(block.markdown)")
    }

    // Conversation items match Turn work blocks 1-for-1 (same diagram models and IDs).
    for (item, workBlock) in zip(conversationItems, workBlocks) {
      guard case .agentBlock(_, let kind, _, let body, _, let diagram) = item.kind else {
        Issue.record("expected agentBlock for \(item.id)")
        continue
      }
      #expect(kind == workBlock.kind)
      #expect(body == workBlock.markdown)
      #expect(diagram == workBlock.diagram)
    }
  }

  @Test func unclosedMermaidFencesStayPlainMarkdownInTopLevelBlockquotesAndLists() {
    let streamingCases = [
      "```mermaid\nflowchart TD\n  A[Start] --> B[End]",
      "> ```mermaid\n> flowchart TD\n>   A[Quoted] --> B[End]",
      "1. Step one\n\n   ```mermaid\n   flowchart TD\n     A[Listed] --> B[End]",
    ]
    for markdown in streamingCases {
      let blocks = agentBlocks(message: "stream", markdown: markdown)
      #expect(!blocks.isEmpty)
      #expect(blocks.allSatisfy { $0.diagram == nil }, "unclosed fence must stay plain Markdown: \(markdown)")
    }
  }

  @Test func ordinaryCodeBlocksRemainPlainCodeWithoutDiagrams() {
    let markdown = """
      ```rust
      fn main() { println!("hello"); }
      ```

      ```
      flowchart TD
        A --> B
      ```

          flowchart TD
            A --> B
      """
    let blocks = agentBlocks(message: "code", markdown: markdown)
    #expect(blocks.count == 3)
    #expect(blocks.allSatisfy { $0.kind == .code && $0.diagram == nil })
  }

  @Test func preservesOriginalRawMarkdownAcrossPairing() {
    let fence = "```mermaid\nflowchart LR\n  A[Client] --> B[Server]\n```"
    let blocks = agentBlocks(message: "msg-raw", markdown: "Intro.\n\n\(fence)\n\nOutro.")
    #expect(blocks.count == 3)
    #expect(blocks[1].markdown == fence)
    #expect(blocks[1].diagram?.source == "flowchart LR\n  A[Client] --> B[Server]")
  }

  @Test func metadataAndSyntaxTokensMatchClientModelWithoutDrift() {
    // 1. `title --> B[Next]` is a node ID named `title`, not a diagram title.
    let nodeNamedTitle = prepareMermaidDiagram(source: "flowchart TD\n  title --> B[Next]")
    #expect(nodeNamedTitle.kind == "Flowchart")
    #expect(nodeNamedTitle.title == nil)
    #expect(nodeNamedTitle.accessibleName == "Flowchart")

    // 2 & 3. `<br/>` breaks and escaped quotes in frontmatter titles are cleaned.
    let quotedTitle = prepareMermaidDiagram(
      source: "---\ntitle: \"Quoted \\\"Title\\\"<br/>Line 2\"\n---\nflowchart TD\n  A --> B")
    #expect(quotedTitle.title == "Quoted \"Title\" Line 2")
    #expect(quotedTitle.accessibleName == "Flowchart: Quoted \"Title\" Line 2")

    // 4. `-->>` is tokenized as a single 4-byte Operator rather than `-->` + `>`.
    let seq = prepareMermaidDiagram(source: "sequenceDiagram\n  A-->>B: Reply")
    let arrow = seq.tokens.first { tok in
      let utf8 = seq.source.utf8
      let start = utf8.index(utf8.startIndex, offsetBy: Int(tok.start))
      let end = utf8.index(utf8.startIndex, offsetBy: Int(tok.end))
      return String(decoding: utf8[start..<end], as: UTF8.self) == "-->>"
    }
    #expect(arrow?.kind == .operator)

    // `MermaidSourceStyler` styles core tokens without dropping text in light or dark mode.
    let lightStyled = MermaidSourceStyler.attributedString(for: seq, colorScheme: .light)
    let darkStyled = MermaidSourceStyler.attributedString(for: seq, colorScheme: .dark)
    #expect(String(lightStyled.characters) == seq.source)
    #expect(String(darkStyled.characters) == seq.source)
    #expect(lightStyled.runs.contains { $0.foregroundColor != nil })
    #expect(darkStyled.runs.contains { $0.foregroundColor != nil })
  }
}

@Suite @MainActor struct MermaidRenderingAndCorpusTests {
  /// Full `PORTABLE_VALID` corpus from `crates/shaman-client-model/src/mermaid/corpus.rs` with every semantic label.
  private static let portableCorpus: [CorpusEntry] = [
    CorpusEntry(
      id: "flowchart_td_branching",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: """
        flowchart TD
          Start([Receive prompt]) --> Check{Valid input?}
          Check -->|Yes| Run[Run turn]
          Check -.->|No| Reject(Return error)
          Run --> Done([Complete])
        """,
      semanticLabels: ["Receive prompt", "Valid input?", "Yes", "Run turn", "No", "Return error", "Complete"]
    ),
    CorpusEntry(
      id: "graph_td_acc_title",
      expectedKind: "Flowchart",
      expectedTitle: "Build pipeline",
      source: """
        graph TD
          accTitle: Build pipeline
          A(Fetch sources) --> B[Compile]
          B --> C[Run tests]
        """,
      semanticLabels: ["Fetch sources", "Compile", "Run tests"]
    ),
    CorpusEntry(
      id: "flowchart_td_subgraph",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: """
        flowchart TD
          Client[Client UI] --> Broker[Broker]
          subgraph Server [Server core]
            Broker --> Store[Session store]
          end
        """,
      semanticLabels: ["Client UI", "Broker", "Server core", "Session store"]
    ),
    CorpusEntry(
      id: "flowchart_lr_compact",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: "flowchart LR\n  A[Input] --> B[Parse] --> C[Emit]",
      semanticLabels: ["Input", "Parse", "Emit"]
    ),
    CorpusEntry(
      id: "flowchart_frontmatter_title",
      expectedKind: "Flowchart",
      expectedTitle: "Request lifecycle",
      source: """
        ---
        title: Request lifecycle
        ---
        flowchart TD
          A[Admit] --> B[Stream]
          B --> C[Settle]
        """,
      semanticLabels: ["Admit", "Stream", "Settle"]
    ),
    CorpusEntry(
      id: "sequence_conversation",
      expectedKind: "Sequence diagram",
      expectedTitle: nil,
      source: """
        sequenceDiagram
          actor U as User
          participant S as Server
          U->>S: Submit prompt
          Note over S: Stream turn
          alt Success
            S-->>U: Final answer
          else Failure
            S-->>U: Error notice
          end
        """,
      semanticLabels: [
        "User", "Server", "Submit prompt", "Stream turn", "Success", "Final answer", "Failure", "Error notice",
      ]
    ),
    CorpusEntry(
      id: "sequence_loop_and_side_notes",
      expectedKind: "Sequence diagram",
      expectedTitle: nil,
      source: """
        sequenceDiagram
          participant A as Agent
          participant B as Broker
          Note left of A: Poll loop
          loop Until settled
            A->>B: Read status
            B-->>A: Snapshot
          end
          Note right of B: Settled
        """,
      semanticLabels: ["Agent", "Broker", "Poll loop", "Until settled", "Read status", "Snapshot", "Settled"]
    ),
    CorpusEntry(
      id: "state_v2_lifecycle",
      expectedKind: "State diagram",
      expectedTitle: nil,
      source: """
        stateDiagram-v2
          [*] --> Idle
          Idle --> Working : prompt
          state Working {
            [*] --> Streaming
            Streaming --> Settling
          }
          Working --> Idle : settled
          Idle --> [*]
        """,
      semanticLabels: ["Idle", "Working", "prompt", "Streaming", "Settling", "settled"]
    ),
    CorpusEntry(
      id: "class_relationships",
      expectedKind: "Class diagram",
      expectedTitle: nil,
      source: """
        classDiagram
          class Provider {
            +String name
            +start()
          }
          class CodexProvider {
            +resume()
          }
          Provider <|-- CodexProvider
          Broker --> Provider : hosts
        """,
      semanticLabels: ["Provider", "name", "start", "CodexProvider", "resume", "Broker", "hosts"]
    ),
  ]

  /// `DESKTOP_EXTENDED` corpus entries from `corpus.rs`, all natively supported by MermaidKit.
  private static let extendedCorpus: [CorpusEntry] = [
    CorpusEntry(
      id: "desktop_pie_chart",
      expectedKind: "Pie chart",
      expectedTitle: "Token share",
      source: """
        pie title Token share
          "Input" : 60
          "Output" : 40
        """,
      semanticLabels: ["Token share", "Input", "Output"]
    ),
    CorpusEntry(
      id: "desktop_er_diagram",
      expectedKind: "Entity relationship diagram",
      expectedTitle: nil,
      source: """
        erDiagram
          SESSION ||--o{ TURN : contains
          TURN ||--o{ MESSAGE : emits
        """,
      semanticLabels: ["SESSION", "TURN", "MESSAGE", "contains", "emits"]
    ),
    CorpusEntry(
      id: "desktop_gantt_chart",
      expectedKind: "Gantt chart",
      expectedTitle: "Release plan",
      source: """
        gantt
          title Release plan
          dateFormat YYYY-MM-DD
          section Build
          Implement :a1, 2026-01-01, 3d
          Verify :after a1, 2d
        """,
      // MermaidKit 2.13.0 renders Gantt sections as color tint bands and narrates section names in alt text;
      // title and task labels appear directly in the SVG text.
      semanticLabels: ["Release plan", "Implement", "Verify"]
    ),
    CorpusEntry(
      id: "desktop_git_graph",
      expectedKind: "Git graph",
      expectedTitle: nil,
      source: """
        gitGraph
          commit id: "init"
          branch feature
          checkout feature
          commit id: "feat"
          checkout main
          merge feature
        """,
      semanticLabels: ["main", "feature", "init", "feat"]
    ),
  ]

  /// `PARTIAL` and wide `OVERSIZED` corpus entries that render natively on iOS.
  private static let partialAndWideCorpus: [CorpusEntry] = [
    CorpusEntry(
      id: "partial_styled_flowchart",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: """
        flowchart TD
          classDef accent fill:#336699,color:#ffffff
          A[Draft] --> B[Published]
          class B accent
          style A fill:#224466,color:#ffffff
        """,
      semanticLabels: ["Draft", "Published"]
    ),
    CorpusEntry(
      id: "partial_unrecognized_statement",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: """
        flowchart TD
          A[Alpha] --> B[Bravo]
          %% unsupported directive line below
          unknownKeyword foo bar baz
        """,
      semanticLabels: ["Alpha", "Bravo"]
    ),
    CorpusEntry(
      id: "oversized_wide_lr_flow",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: "flowchart LR\n  A[Ingress] --> B[Auth] --> C[Store] --> D[Renderer]",
      semanticLabels: ["Ingress", "Auth", "Store", "Renderer"]
    ),
    CorpusEntry(
      id: "oversized_exceeds_tui_column",
      expectedKind: "Flowchart",
      expectedTitle: nil,
      source: "flowchart LR\n  A[Ingress Gateway] --> B[Auth Service] --> C[Session Store] --> D[Transcript Renderer]",
      semanticLabels: ["Ingress Gateway", "Auth Service", "Session Store", "Transcript Renderer"]
    ),
  ]

  @Test func verifiesEverySemanticLabelInPortableExtendedPartialAndWideCorpusAgainstSVG() {
    let lightTheme = MermaidRenderEngine.theme(colorScheme: .light)
    let spacing = MermaidRenderEngine.spacing(for: .large)

    for entry in Self.portableCorpus + Self.extendedCorpus + Self.partialAndWideCorpus {
      let diagram = prepareMermaidDiagram(source: entry.source)
      #expect(diagram.kind == entry.expectedKind, "kind mismatch for \(entry.id)")
      #expect(diagram.title == entry.expectedTitle, "title mismatch for \(entry.id)")
      #expect(diagram.fallbackReason == nil, "unexpected core fallback for \(entry.id)")

      // Verify both light and dark raster renders succeed with positive dimensions and alt text.
      var renderedAltText = ""
      for scheme in [ColorScheme.light, ColorScheme.dark] {
        switch MermaidRenderEngine.render(diagram: diagram, colorScheme: scheme) {
        case .rendered(let image, let altText, _):
          #expect(image.size.width > 10 && image.size.height > 10, "tiny image for \(entry.id)")
          #expect(!altText.isEmpty, "missing alt text for \(entry.id)")
          renderedAltText = altText
        case .fallback(let reason):
          Issue.record("expected \(entry.id) to render in \(scheme), got fallback: \(reason)")
        }
      }

      // Verify EVERY semantic label from `corpus.rs` is actually drawn in the rendered SVG output.
      guard let svg = MermaidRenderer.svg(source: diagram.source, theme: lightTheme, spacing: spacing) else {
        Issue.record("expected MermaidRenderer.svg to succeed for \(entry.id)")
        continue
      }
      let drawnText = svgPlainText(svg)
      for label in entry.semanticLabels {
        #expect(
          drawnText.contains(label),
          "corpus case \(entry.id) missing semantic label '\(label)' in rendered SVG text: \(drawnText)")
      }
      if entry.id == "desktop_gantt_chart" {
        #expect(
          renderedAltText.contains("Build"),
          "expected Gantt section name 'Build' in VoiceOver alt text: \(renderedAltText)")
      }
    }
  }

  @Test func oversizedCorpusGeneratorsAndLongDiagramsFallBackToReadableSourceWithReason() {
    let words = mermaidWords()

    // 1. `oversized_item_limit_flowchart()` — 410 chained edges (> 400-item limit).
    var itemLimitSource = "flowchart TD\n"
    for i in 0..<410 {
      itemLimitSource += "  N\(i)[Step \(i)] --> N\(i + 1)[Step \(i + 1)]\n"
    }
    let itemLimitDiagram = prepareMermaidDiagram(source: itemLimitSource)
    switch MermaidRenderEngine.render(diagram: itemLimitDiagram, colorScheme: .light) {
    case .fallback(let reason):
      #expect(reason == "Diagram exceeds limit of 400 items")
    case .rendered:
      Issue.record("410-edge flowchart must fall back rather than shrinking past legibility")
    }

    // 2. `oversized_nesting_depth_flowchart()` — 10 nested subgraphs (> 8-level limit).
    var nestingSource = "flowchart TD\n"
    for depth in 0..<10 {
      nestingSource += "\(String(repeating: "  ", count: depth + 1))subgraph S\(depth)[Layer \(depth)]\n"
    }
    nestingSource += "\(String(repeating: "  ", count: 11))A[Deep] --> B[Node]\n"
    for depth in stride(from: 9, through: 0, by: -1) {
      nestingSource += "\(String(repeating: "  ", count: depth + 1))end\n"
    }
    let nestingDiagram = prepareMermaidDiagram(source: nestingSource)
    switch MermaidRenderEngine.render(diagram: nestingDiagram, colorScheme: .light) {
    case .fallback(let reason):
      #expect(reason == "Diagram exceeds maximum nesting depth (8)")
    case .rendered:
      Issue.record("10-level nested subgraph flowchart must fall back")
    }

    // 3. `oversized_source_bytes_flowchart()` — > 66 KiB source byte cap.
    var bytesSource = "flowchart TD\n"
    var idx = 0
    while bytesSource.utf8.count <= 66 * 1024 {
      bytesSource += "  N\(idx)[Long label number \(idx) for byte limit check] --> N\(idx + 1)\n"
      idx += 1
    }
    let bytesDiagram = prepareMermaidDiagram(source: bytesSource)
    switch MermaidRenderEngine.render(diagram: bytesDiagram, colorScheme: .light) {
    case .fallback(let reason):
      #expect(reason == words.tooLarge)
    case .rendered:
      Issue.record("66 KiB source must fall back with too-large reason")
    }

    // 4. Diagram under 400 items whose unscaled layout still exceeds MermaidKit's 4000pt raster cap.
    var tallSource = "flowchart TD\n"
    for i in 0..<80 {
      tallSource += "  N\(i)[Stage \(i)] --> N\(i + 1)[Stage \(i + 1)]\n"
    }
    let tallDiagram = prepareMermaidDiagram(source: tallSource)
    #expect(tallDiagram.fallbackReason == nil, "80 edges should pass core item cap and hit scene dimension guard")
    switch MermaidRenderEngine.render(diagram: tallDiagram, colorScheme: .light) {
    case .fallback(let reason):
      #expect(reason == words.tooLarge)
    case .rendered:
      Issue.record("diagram taller than 4000pt must fall back with too-large reason rather than shrinking")
    }
  }

  @Test func emptyBareHeadersAndMalformedSyntaxFallBackWithDistinctReasons() {
    let words = mermaidWords()

    // Empty / comment-only source.
    let empty = prepareMermaidDiagram(source: "   \n%% only a comment\n")
    if case .fallback(let reason) = MermaidRenderEngine.render(diagram: empty, colorScheme: .light) {
      #expect(reason == words.emptySource)
    } else {
      Issue.record("expected empty source to fall back")
    }

    // Bare headers with no body content must fall back rather than draw an empty card.
    for bareSource in ["graph", "flowchart TD\n  %% nothing here", "sequenceDiagram"] {
      let bare = prepareMermaidDiagram(source: bareSource)
      if case .fallback(let reason) = MermaidRenderEngine.render(diagram: bare, colorScheme: .light) {
        #expect(reason == words.noDrawableItems, "unexpected reason for bare header '\(bareSource)': \(reason)")
        #expect(reason != words.tooLarge)
      } else {
        Issue.record("expected bare header '\(bareSource)' to fall back instead of drawing an empty card")
      }
    }

    // Recognized header with broken syntax (no valid items) falls back with a non-too-large reason.
    let broken = prepareMermaidDiagram(source: "flowchart TD\n  --> <-- :::")
    if case .fallback(let reason) = MermaidRenderEngine.render(diagram: broken, colorScheme: .light) {
      #expect(!reason.isEmpty)
      #expect(reason != words.tooLarge)
    } else {
      Issue.record("expected broken flowchart to fall back")
    }

    // Unknown diagram header names the unsupported type via core helper.
    let unknown = prepareMermaidDiagram(source: "unknownDiagramType\n  a -> b")
    if case .fallback(let reason) = MermaidRenderEngine.render(diagram: unknown, colorScheme: .light) {
      #expect(reason == mermaidUnsupportedReason(header: "unknownDiagramType"))
    } else {
      Issue.record("expected unknown diagram type to fall back")
    }
  }

  @Test func adaptsThemesToLightDarkDynamicTypeAndNarrowSizing() {
    let lightTheme = MermaidRenderEngine.theme(colorScheme: .light)
    let darkTheme = MermaidRenderEngine.theme(colorScheme: .dark)
    #expect(!lightTheme.prefersDark)
    #expect(darkTheme.prefersDark)

    let diagram = prepareMermaidDiagram(source: "flowchart TD\n  A[Start] --> B[End]")
    guard
      case .rendered(let regularImage, _, _) = MermaidRenderEngine.render(
        diagram: diagram, colorScheme: .light, dynamicTypeSize: .large),
      case .rendered(let largeImage, _, _) = MermaidRenderEngine.render(
        diagram: diagram, colorScheme: .light, dynamicTypeSize: .accessibility3)
    else {
      Issue.record("expected flowchart to render at both large and accessibility3 Dynamic Type sizes")
      return
    }
    #expect(largeImage.size.width > regularImage.size.width)
    #expect(largeImage.size.height > regularImage.size.height)

    // Wide diagram on narrow 300pt viewport stops at readable scale floor and scrolls horizontally.
    let wideNatural = CGSize(width: 900, height: 180)
    let narrowDisplay = MermaidRenderEngine.displaySize(
      naturalSize: wideNatural, availableWidth: 300, dynamicTypeSize: .large)
    #expect(narrowDisplay.width > 300)
    let a11yDisplay = MermaidRenderEngine.displaySize(
      naturalSize: wideNatural, availableWidth: 300, dynamicTypeSize: .accessibility2)
    #expect(a11yDisplay.width > narrowDisplay.width)
  }

  @Test func toggleStoreSwitchesEachDiagramIndependently() {
    let store = MermaidToggleStore()
    #expect(!store.isShowingSource("msg#1"))
    #expect(!store.isShowingSource("msg#2"))

    store.toggle("msg#1")
    #expect(store.isShowingSource("msg#1"))
    #expect(!store.isShowingSource("msg#2"))

    store.toggle("msg#1")
    #expect(!store.isShowingSource("msg#1"))
  }
}

@Suite @MainActor struct MermaidViewerAndExportTests {
  @Test func viewportFitResetZoomBoundsPanClampingAndRotation() {
    // Wide diagram inside a portrait phone viewport.
    var viewport = MermaidViewport(
      contentSize: CGSize(width: 1000, height: 300), viewportSize: CGSize(width: 360, height: 600))
    #expect(viewport.isFitted)
    #expect(viewport.offset == .zero)
    let portraitFit = viewport.zoom
    #expect(portraitFit < 0.4 && portraitFit >= viewport.minZoom)

    // Rotating to landscape while fitted recalculates fitScale cleanly to use the wider canvas.
    viewport.resizeViewport(to: CGSize(width: 740, height: 280))
    #expect(viewport.isFitted)
    #expect(viewport.offset == .zero)
    #expect(viewport.zoom > portraitFit)

    // Reset moves to native 100% centered and exits fit mode.
    viewport.reset()
    #expect(!viewport.isFitted)
    #expect(viewport.zoom == 1.0)
    #expect(viewport.zoomPercent == 100)
    #expect(viewport.offset == .zero)

    // Zoom in/out respect minZoom and maxZoom caps.
    for _ in 0..<25 { viewport.zoomIn() }
    #expect(viewport.zoom == MermaidViewport.maxZoom)
    #expect(!viewport.canZoomIn)
    #expect(viewport.canZoomOut)

    for _ in 0..<30 { viewport.zoomOut() }
    #expect(viewport.zoom == viewport.minZoom)
    #expect(!viewport.canZoomOut)
    #expect(viewport.canZoomIn)

    // Pan and accessible directional pan clamp cleanly without losing the diagram offscreen.
    viewport.reset()
    viewport.panRight()
    #expect(viewport.offset.width < 0)
    viewport.panLeft()
    #expect(abs(viewport.offset.width) < 0.01)
    viewport.panUp()
    #expect(viewport.offset.height > 0)
    viewport.panDown()
    #expect(abs(viewport.offset.height) < 0.01)

    viewport.pan(by: CGSize(width: 100_000, height: -100_000))
    let clampedLandscape = viewport.offset
    #expect(clampedLandscape.width < 10_000)
    #expect(clampedLandscape.height > -10_000)

    // Rotating from portrait (larger horizontal pan limit) to landscape while manually zoomed keeps zoom and
    // re-clamps pan into the tighter landscape bounds.
    viewport.resizeViewport(to: CGSize(width: 360, height: 600))
    viewport.setZoom(2.0)
    viewport.pan(by: CGSize(width: 10_000, height: 10_000))
    let portraitMaxOffset = viewport.offset
    viewport.resizeViewport(to: CGSize(width: 740, height: 280))
    #expect(!viewport.isFitted)
    #expect(viewport.zoom == 2.0)
    let landscapeExpectedClamp = viewport.clampedOffset(portraitMaxOffset, zoom: 2.0)
    #expect(viewport.offset == landscapeExpectedClamp)
    #expect(viewport.offset.width < portraitMaxOffset.width)

    // Fit restores full visibility and zero offset in portrait.
    viewport.resizeViewport(to: CGSize(width: 360, height: 600))
    viewport.fit()
    #expect(viewport.isFitted)
    #expect(viewport.offset == .zero)
    #expect(abs(viewport.zoom - portraitFit) < 0.001)
  }

  @Test func fitDoesNotCropLargeWideAndTallDiagramsInPortraitAndLandscape() {
    // 12-node LR flowchart in portrait phone viewport fits below 25% without cropping.
    let wideChain = (0..<12).map { "N\($0)[Service Node \($0)]" }.joined(separator: " --> ")
    let wideDiagram = prepareMermaidDiagram(source: "flowchart LR\n  \(wideChain)")
    guard case .rendered(let wideImage, _, _) = MermaidRenderEngine.render(diagram: wideDiagram, colorScheme: .light)
    else {
      Issue.record("expected 12-node LR flowchart to render")
      return
    }
    let portrait = CGSize(width: 360, height: 600)
    let wideViewport = MermaidViewport(contentSize: wideImage.size, viewportSize: portrait)
    #expect(wideViewport.fitScale < MermaidViewport.defaultMinZoom)
    #expect(wideViewport.zoom == wideViewport.fitScale)
    #expect(wideViewport.minZoom == wideViewport.fitScale)
    #expect(wideImage.size.width * wideViewport.zoom <= portrait.width - MermaidViewport.fitPadding * 2 + 0.5)
    #expect(wideImage.size.height * wideViewport.zoom <= portrait.height - MermaidViewport.fitPadding * 2 + 0.5)

    // 12-node TD flowchart in landscape phone viewport fits below 25% without cropping.
    let tallChain = (0..<12).map { "S\($0)[Pipeline Stage \($0)]" }.joined(separator: " --> ")
    let tallDiagram = prepareMermaidDiagram(source: "flowchart TD\n  \(tallChain)")
    guard case .rendered(let tallImage, _, _) = MermaidRenderEngine.render(diagram: tallDiagram, colorScheme: .light)
    else {
      Issue.record("expected 12-node TD flowchart to render")
      return
    }
    let landscape = CGSize(width: 740, height: 260)
    let tallViewport = MermaidViewport(contentSize: tallImage.size, viewportSize: landscape)
    #expect(tallViewport.fitScale < MermaidViewport.defaultMinZoom)
    #expect(tallViewport.zoom == tallViewport.fitScale)
    #expect(tallViewport.minZoom == tallViewport.fitScale)
    #expect(tallImage.size.width * tallViewport.zoom <= landscape.width - MermaidViewport.fitPadding * 2 + 0.5)
    #expect(tallImage.size.height * tallViewport.zoom <= landscape.height - MermaidViewport.fitPadding * 2 + 0.5)
  }

  @Test func livePinchPreviewMatchesCommittedSetZoomWithNonZeroPanOffset() {
    var viewport = MermaidViewport(
      contentSize: CGSize(width: 1200, height: 900), viewportSize: CGSize(width: 390, height: 700))
    viewport.reset()
    viewport.setZoom(1.5)
    viewport.pan(by: CGSize(width: 180, height: -120))
    #expect(abs(viewport.offset.width) > 10 && abs(viewport.offset.height) > 10)

    for ratio: CGFloat in [0.4, 0.75, 1.35, 2.2, 10.0] {
      let live = viewport.preview(pinchScale: ratio)
      var committed = viewport
      committed.setZoom(committed.zoom * ratio)
      #expect(abs(live.zoom - committed.zoom) < 0.0001, "zoom mismatch for pinch ratio \(ratio)")
      #expect(abs(live.offset.width - committed.offset.width) < 0.0001, "offset.x jump on release for ratio \(ratio)")
      #expect(
        abs(live.offset.height - committed.offset.height) < 0.0001, "offset.y jump on release for ratio \(ratio)")
    }
  }

  @Test func exportPayloadsProduceValidSVGAndPNGWithCleanFilenamesAndUTTypes() throws {
    let titled = prepareMermaidDiagram(
      source: """
        ---
        title: Request / Auth Flow!
        ---
        flowchart LR
          Client[iOS Client] --> Gateway[API Gateway]
        """)
    #expect(titled.svgFilename == "request-auth-flow.svg")
    #expect(titled.pngFilename == "request-auth-flow.png")

    let svg = try #require(MermaidExporter.svgPayload(for: titled, colorScheme: .light))
    #expect(svg.format == .svg)
    #expect(svg.filename == "request-auth-flow.svg")
    #expect(svg.contentType == .svg)
    #expect(MermaidExporter.isValidSVG(svg.data))
    let svgText = try #require(String(data: svg.data, encoding: .utf8))
    #expect(svgText.contains("iOS Client"))
    #expect(svgText.contains("API Gateway"))

    let png = try #require(MermaidExporter.pngPayload(for: titled, colorScheme: .dark))
    #expect(png.format == .png)
    #expect(png.filename == "request-auth-flow.png")
    #expect(png.contentType == .png)
    #expect(MermaidExporter.isValidPNG(png.data))
    let decodedImage = try #require(UIImage(data: png.data))
    #expect(decodedImage.size.width > 10 && decodedImage.size.height > 10)

    // Fallback / unparseable diagrams produce no SVG or PNG export payload.
    let broken = prepareMermaidDiagram(source: "unknownDiagramType\n  a -> b")
    #expect(MermaidExporter.svgPayload(for: broken, colorScheme: .light) == nil)
    #expect(MermaidExporter.pngPayload(for: broken, colorScheme: .light) == nil)
  }

  @Test func preparedShareMaterializesCleanTempFileSuppliesItemSourceAndCleansUp() throws {
    let diagram = prepareMermaidDiagram(source: "sequenceDiagram\n  Alice->>Bob: Hello")
    for payload in [
      try #require(MermaidExporter.svgPayload(for: diagram, colorScheme: .light)),
      try #require(MermaidExporter.pngPayload(for: diagram, colorScheme: .light)),
    ] {
      let prepared = try MermaidPreparedShare.writeTemporaryFile(for: payload)
      #expect(prepared.fileURL.lastPathComponent == payload.filename)
      #expect(FileManager.default.fileExists(atPath: prepared.fileURL.path))
      let onDisk = try Data(contentsOf: prepared.fileURL)
      #expect(onDisk == payload.data)

      let source = MermaidShareItemSource(prepared: prepared)
      let dummyVC = UIActivityViewController(activityItems: [source], applicationActivities: nil)
      #expect((source.activityViewControllerPlaceholderItem(dummyVC) as? URL) == prepared.fileURL)
      #expect((source.activityViewController(dummyVC, itemForActivityType: nil) as? URL) == prepared.fileURL)
      #expect(source.activityViewController(dummyVC, subjectForActivityType: nil) == diagram.accessibleName)
      #expect(
        source.activityViewController(dummyVC, dataTypeIdentifierForActivityType: nil)
          == payload.contentType.identifier)
      let metadata = try #require(source.activityViewControllerLinkMetadata(dummyVC))
      #expect(metadata.title == payload.filename)

      prepared.cleanup()
      #expect(!FileManager.default.fileExists(atPath: prepared.directoryURL.path))
    }

    // Deallocating `MermaidPreparedShare` without calling `cleanup()` removes the temp directory automatically.
    let svgPayload = try #require(MermaidExporter.svgPayload(for: diagram, colorScheme: .light))
    let leakedDirURL: URL = try {
      let temp = try MermaidPreparedShare.writeTemporaryFile(for: svgPayload)
      #expect(FileManager.default.fileExists(atPath: temp.fileURL.path))
      return temp.directoryURL
    }()
    #expect(!FileManager.default.fileExists(atPath: leakedDirURL.path))
  }

  @Test func coreOwnsDiagramLabelsAndViewportDescriptions() {
    let diagram = prepareMermaidDiagram(source: "---\ntitle: Auth Flow\n---\nflowchart TD\n  A --> B")
    #expect(diagram.expandLabel == "Expand, Flowchart: Auth Flow")
    #expect(diagram.moreActionsLabel == "Diagram actions, Flowchart: Auth Flow")
    #expect(diagram.sourceHeading == "Flowchart: Auth Flow · source")
    #expect(mermaidZoomPercent(zoomPercent: 125) == "125%")
    #expect(
      mermaidViewportDescription(zoomPercent: 150, offsetX: -12, offsetY: 8, altText: "Flowchart with 2 nodes")
        == "150%, offset -12, 8. Flowchart with 2 nodes")
  }

  @Test func shareCompletionClassifiesCompletedCancelledAndFailed() {
    #expect(
      classifyShareCompletion(activityType: .copyToPasteboard, completed: true, error: nil)
        == .completed(activityType: UIActivity.ActivityType.copyToPasteboard.rawValue))
    #expect(classifyShareCompletion(activityType: nil, completed: false, error: nil) == .cancelled)
    #expect(classifyShareCompletion(activityType: .airDrop, completed: false, error: nil) == .cancelled)
    let err = NSError(domain: "ShamanTest", code: 7, userInfo: [NSLocalizedDescriptionKey: "Disk full"])
    #expect(classifyShareCompletion(activityType: nil, completed: false, error: err) == .failed(message: "Disk full"))
  }

  @Test func copyHelpersPreserveRawSourcePNGImageAndOriginalMermaidFence() throws {
    let pasteboard = UIPasteboard.withUniqueName()
    defer { UIPasteboard.remove(withName: pasteboard.name) }

    let fence = "```mermaid\nflowchart TD\n  A[Start] --> B[Finish]\n```"
    let fullMarkdown = "Summary:\n\n\(fence)\n\nDone."
    let diagram = prepareMermaidDiagram(source: "flowchart TD\n  A[Start] --> B[Finish]")

    MermaidExporter.copySource(diagram, to: pasteboard)
    #expect(pasteboard.string == "flowchart TD\n  A[Start] --> B[Finish]")
    #expect(!(pasteboard.string ?? "").contains("```"))

    MermaidExporter.copyMarkdown(fullMarkdown, to: pasteboard)
    #expect(pasteboard.string == fullMarkdown)
    #expect((pasteboard.string ?? "").contains("```mermaid"))

    let copiedImage = MermaidExporter.copyImage(for: diagram, colorScheme: .light, to: pasteboard)
    #expect(copiedImage)
    let pngData = try #require(pasteboard.data(forPasteboardType: UTType.png.identifier))
    #expect(MermaidExporter.isValidPNG(pngData))
    #expect(pasteboard.image != nil)
  }

  @Test func viewerCoordinatorTracksOriginResolvesLiveMarkdownAndRequestsFocusOnCoverDismissal() {
    let coordinator = MermaidViewerCoordinator()
    let diagram = prepareMermaidDiagram(source: "flowchart TD\n  A --> B")
    var liveMarkdown = "Partial intro.\n\n```mermaid\nflowchart TD\n  A --> B\n```"

    coordinator.open(originID: "msg-1#diagram-2", diagram: diagram, resolveMarkdown: { liveMarkdown })
    #expect(coordinator.presented?.originID == "msg-1#diagram-2")
    #expect(coordinator.focusRequest == nil)

    // Markdown updated after opening (e.g. streaming finished) is returned live when Copy Markdown is invoked.
    liveMarkdown += "\n\nFinal conclusion after stream."
    #expect(coordinator.presented?.resolveMarkdown() == liveMarkdown)

    coordinator.dismiss()
    #expect(coordinator.presented == nil)
    #expect(coordinator.focusRequest == nil, "focus returns once the cover has finished dismissing")

    coordinator.handleCoverDismissed()
    #expect(coordinator.focusRequest?.targetID == "msg-1#diagram-2")
    if let request = coordinator.focusRequest {
      coordinator.consumeFocusRequest(request)
    }
    #expect(coordinator.focusRequest == nil)
  }

  #if DEBUG
    @Test func fakeMermaidSessionPreservesOriginalMarkdownWithFences() {
      let window = FakeWindow(.mermaid)
      let model = SessionModel(core: window, session: FakeConversation.mermaidSessionID)
      let original = model.messageMarkdown(for: "answer")
      #expect(original == FakeConversation.mermaidAnswerMarkdown)
      #expect(original?.contains("```mermaid") == true)
      let workOriginal = model.messageMarkdown(for: "message:mermaid-note")
      #expect(workOriginal == FakeConversation.mermaidWorkMarkdown)
      #expect(workOriginal?.contains("```mermaid") == true)
    }
  #endif
}
