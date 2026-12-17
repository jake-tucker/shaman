import LinkPresentation
import MermaidLayout
import MermaidRender
import ShamanCore
import SwiftUI
import UIKit
import UniformTypeIdentifiers
import os

/// Export file formats offered for native sharing of a rendered Mermaid diagram.
public enum MermaidShareFormat: String, Sendable, Equatable {
  case svg
  case png

  public var contentType: UTType {
    switch self {
    case .svg: .svg
    case .png: .png
    }
  }
}

/// Prepared export payload handed to the native share sheet or verified by tests.
public struct MermaidExportPayload: Sendable, Equatable, Identifiable {
  public let id: UUID
  public let format: MermaidShareFormat
  public let filename: String
  public let contentType: UTType
  public let data: Data
  public let title: String

  public init(
    id: UUID = UUID(), format: MermaidShareFormat, filename: String, contentType: UTType, data: Data, title: String
  ) {
    self.id = id
    self.format = format
    self.filename = filename
    self.contentType = contentType
    self.data = data
    self.title = title
  }
}

/// Result reported when a native share sheet completes, is cancelled, or fails.
public enum MermaidShareOutcome: Equatable, Sendable {
  case completed(activityType: String?)
  case cancelled
  case failed(message: String)
}

/// A temporary file materialized on disk so iOS share targets (Files, AirDrop, Mail, Messages) receive a clean
/// filename and UTType, cleaned up automatically once the share sheet settles, is swiped away, or is deallocated.
public final class MermaidPreparedShare: Identifiable, @unchecked Sendable {
  public let id: UUID
  public let payload: MermaidExportPayload
  public let directoryURL: URL
  public let fileURL: URL
  private let cleaned = OSAllocatedUnfairLock(initialState: false)

  private init(payload: MermaidExportPayload, directoryURL: URL, fileURL: URL) {
    self.id = payload.id
    self.payload = payload
    self.directoryURL = directoryURL
    self.fileURL = fileURL
  }

  deinit {
    cleanup()
  }

  /// Writes `payload` to a uniquely scoped temporary directory under its clean `payload.filename`.
  public static func writeTemporaryFile(for payload: MermaidExportPayload) throws -> MermaidPreparedShare {
    let directory = FileManager.default.temporaryDirectory
      .appendingPathComponent("shaman-mermaid-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    let fileURL = directory.appendingPathComponent(payload.filename, isDirectory: false)
    do {
      try payload.data.write(to: fileURL, options: .atomic)
    } catch {
      try? FileManager.default.removeItem(at: directory)
      throw error
    }
    return MermaidPreparedShare(payload: payload, directoryURL: directory, fileURL: fileURL)
  }

  /// Removes the temporary export directory and file from disk (idempotent and thread-safe).
  public func cleanup() {
    let shouldRemove = cleaned.withLock { alreadyCleaned in
      if alreadyCleaned { return false }
      alreadyCleaned = true
      return true
    }
    guard shouldRemove else { return }
    try? FileManager.default.removeItem(at: directoryURL)
  }
}

/// Builds validated SVG and PNG export payloads and handles pasteboard copying for Mermaid diagrams.
enum MermaidExporter {
  private static let pngSignature: [UInt8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]

  /// Renders a standalone UTF-8 SVG document payload for `diagram`, or `nil` when `diagram` cannot be rendered.
  @MainActor
  static func svgPayload(
    for diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme, contrast: ColorSchemeContrast = .standard,
    dynamicTypeSize: DynamicTypeSize = .large
  ) -> MermaidExportPayload? {
    guard diagram.fallbackReason == nil, MermaidParser.parse(diagram.source) != nil else {
      return nil
    }
    let resolvedTheme = MermaidRenderEngine.theme(colorScheme: colorScheme, contrast: contrast)
    let resolvedSpacing = MermaidRenderEngine.spacing(for: dynamicTypeSize)
    guard
      let scene = MermaidRenderer.renderScene(
        source: diagram.source, theme: resolvedTheme, spacing: resolvedSpacing),
      !scene.elements.isEmpty, scene.size.width > 1, scene.size.height > 1,
      max(scene.size.width, scene.size.height) <= MermaidRenderEngine.maxCanvasDimension
    else {
      return nil
    }
    let svg = SVGRenderer.svg(scene)
    guard svg.contains("<svg"), svg.contains("</svg>") else {
      return nil
    }
    let data = Data(svg.utf8)
    guard !data.isEmpty else { return nil }
    return MermaidExportPayload(
      format: .svg, filename: diagram.svgFilename, contentType: .svg, data: data, title: diagram.accessibleName)
  }

  /// Renders a PNG payload for `diagram`, or `nil` when `diagram` cannot be rendered.
  @MainActor
  static func pngPayload(
    for diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme, contrast: ColorSchemeContrast = .standard,
    dynamicTypeSize: DynamicTypeSize = .large
  ) -> MermaidExportPayload? {
    guard
      case .rendered(let image, _, _) = MermaidRenderEngine.render(
        diagram: diagram, colorScheme: colorScheme, contrast: contrast, dynamicTypeSize: dynamicTypeSize),
      let data = image.pngData(), isValidPNG(data)
    else {
      return nil
    }
    return MermaidExportPayload(
      format: .png, filename: diagram.pngFilename, contentType: .png, data: data, title: diagram.accessibleName)
  }

  /// Returns `true` when `data` begins with the 8-byte PNG signature.
  static func isValidPNG(_ data: Data) -> Bool {
    data.count > pngSignature.count && data.prefix(pngSignature.count).elementsEqual(pngSignature)
  }

  /// Returns `true` when `data` decodes as UTF-8 containing an `<svg` root element and closing `</svg>`.
  static func isValidSVG(_ data: Data) -> Bool {
    guard let text = String(data: data, encoding: .utf8) else { return false }
    return text.contains("<svg") && text.contains("</svg>")
  }

  /// Copies raw Mermaid source (without fences) to `pasteboard`.
  @MainActor
  static func copySource(_ diagram: ShamanCore.MermaidDiagram, to pasteboard: UIPasteboard = .general) {
    pasteboard.string = diagram.source
  }

  /// Copies Markdown preserving original Mermaid fences verbatim to `pasteboard`.
  @MainActor
  static func copyMarkdown(_ markdown: String, to pasteboard: UIPasteboard = .general) {
    pasteboard.string = markdown
  }

  /// Copies PNG bytes to `pasteboard` under `UTType.png`, populating both raw PNG data and `pasteboard.image`.
  @MainActor
  static func copyPNGData(_ pngData: Data, to pasteboard: UIPasteboard = .general) {
    pasteboard.setItems([[UTType.png.identifier: pngData]], options: [:])
  }

  /// Renders `diagram` to PNG and copies it to `pasteboard`. Returns `true` on success.
  @MainActor
  @discardableResult
  static func copyImage(
    for diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme, contrast: ColorSchemeContrast = .standard,
    dynamicTypeSize: DynamicTypeSize = .large, to pasteboard: UIPasteboard = .general
  ) -> Bool {
    guard
      let payload = pngPayload(
        for: diagram, colorScheme: colorScheme, contrast: contrast, dynamicTypeSize: dynamicTypeSize)
    else {
      return false
    }
    copyPNGData(payload.data, to: pasteboard)
    return true
  }
}

/// Supplies the prepared export file, UTType, title, and share-sheet preview metadata to `UIActivityViewController`.
public final class MermaidShareItemSource: NSObject, UIActivityItemSource {
  public let prepared: MermaidPreparedShare

  public init(prepared: MermaidPreparedShare) {
    self.prepared = prepared
    super.init()
  }

  public func activityViewControllerPlaceholderItem(_ activityViewController: UIActivityViewController) -> Any {
    prepared.fileURL
  }

  public func activityViewController(
    _ activityViewController: UIActivityViewController, itemForActivityType activityType: UIActivity.ActivityType?
  ) -> Any? {
    prepared.fileURL
  }

  public func activityViewController(
    _ activityViewController: UIActivityViewController, subjectForActivityType activityType: UIActivity.ActivityType?
  ) -> String {
    prepared.payload.title
  }

  public func activityViewController(
    _ activityViewController: UIActivityViewController,
    dataTypeIdentifierForActivityType activityType: UIActivity.ActivityType?
  ) -> String {
    prepared.payload.contentType.identifier
  }

  public func activityViewControllerLinkMetadata(_ activityViewController: UIActivityViewController) -> LPLinkMetadata?
  {
    let metadata = LPLinkMetadata()
    metadata.title = prepared.payload.filename
    metadata.originalURL = prepared.fileURL
    if prepared.payload.format == .png, let image = UIImage(data: prepared.payload.data) {
      metadata.imageProvider = NSItemProvider(object: image)
    }
    return metadata
  }
}

/// Translates `UIActivityViewController`'s completion callback arguments into a typed `MermaidShareOutcome`.
func classifyShareCompletion(
  activityType: UIActivity.ActivityType?, completed: Bool, error: (any Error)?
) -> MermaidShareOutcome {
  if let error {
    return .failed(message: error.localizedDescription)
  }
  if completed {
    return .completed(activityType: activityType?.rawValue)
  }
  return .cancelled
}

/// Native iOS share sheet wrapping `UIActivityViewController`, cleaning up its temporary file on completion,
/// cancellation, and interactive swipe-dismissal alike.
struct MermaidShareSheet: UIViewControllerRepresentable {
  let prepared: MermaidPreparedShare
  let onFinish: @MainActor (MermaidShareOutcome) -> Void

  @MainActor
  final class Coordinator {
    let prepared: MermaidPreparedShare
    let onFinish: @MainActor (MermaidShareOutcome) -> Void
    private var finished = false

    init(prepared: MermaidPreparedShare, onFinish: @escaping @MainActor (MermaidShareOutcome) -> Void) {
      self.prepared = prepared
      self.onFinish = onFinish
    }

    func finish(_ outcome: MermaidShareOutcome) {
      guard !finished else { return }
      finished = true
      prepared.cleanup()
      onFinish(outcome)
    }

    func finishIfNeeded() {
      finish(.cancelled)
    }
  }

  func makeCoordinator() -> Coordinator {
    Coordinator(prepared: prepared, onFinish: onFinish)
  }

  func makeUIViewController(context: Context) -> UIActivityViewController {
    let itemSource = MermaidShareItemSource(prepared: prepared)
    let controller = UIActivityViewController(activityItems: [itemSource], applicationActivities: nil)
    let coordinator = context.coordinator
    controller.completionWithItemsHandler = { activityType, completed, _, error in
      let outcome = classifyShareCompletion(activityType: activityType, completed: completed, error: error)
      if Thread.isMainThread {
        MainActor.assumeIsolated {
          coordinator.finish(outcome)
        }
      } else {
        DispatchQueue.main.sync {
          MainActor.assumeIsolated {
            coordinator.finish(outcome)
          }
        }
      }
    }
    if let popover = controller.popoverPresentationController {
      popover.permittedArrowDirections = []
    }
    return controller
  }

  func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {
    if let popover = uiViewController.popoverPresentationController, popover.sourceView == nil {
      popover.sourceView = uiViewController.view
      popover.sourceRect = CGRect(
        x: uiViewController.view.bounds.midX, y: uiViewController.view.bounds.midY, width: 1, height: 1)
    }
  }

  static func dismantleUIViewController(_ uiViewController: UIActivityViewController, coordinator: Coordinator) {
    coordinator.finishIfNeeded()
  }
}

/// Shared copy/share/status-announcement controller used by both `MermaidDiagramBlock` and `MermaidViewerScreen`.
@MainActor @Observable
final class MermaidActionSession {
  var statusMessage: String?
  var preparedShare: MermaidPreparedShare?
  @ObservationIgnored private var statusTask: Task<Void, Never>?

  func copySource(
    _ diagram: ShamanCore.MermaidDiagram, actions: MermaidActionHandlers, words: MermaidWords, statusStands: Duration
  ) {
    actions.copyText(diagram.source)
    announceStatus(words.copiedSource, stands: statusStands)
  }

  func copyMarkdown(
    _ markdown: String, actions: MermaidActionHandlers, words: MermaidWords, statusStands: Duration
  ) {
    actions.copyText(markdown)
    announceStatus(words.copiedMarkdown, stands: statusStands)
  }

  func copyImage(
    for diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme, contrast: ColorSchemeContrast,
    dynamicTypeSize: DynamicTypeSize, actions: MermaidActionHandlers, words: MermaidWords, statusStands: Duration
  ) {
    guard
      let payload = MermaidExporter.pngPayload(
        for: diagram, colorScheme: colorScheme, contrast: contrast, dynamicTypeSize: dynamicTypeSize)
    else {
      announceStatus(words.copyImageFailed, stands: statusStands)
      return
    }
    actions.copyPNG(payload.data)
    announceStatus(words.copiedImage, stands: statusStands)
  }

  func share(
    format: MermaidShareFormat, diagram: ShamanCore.MermaidDiagram, colorScheme: ColorScheme,
    contrast: ColorSchemeContrast, dynamicTypeSize: DynamicTypeSize, actions: MermaidActionHandlers,
    words: MermaidWords, statusStands: Duration
  ) {
    let payload: MermaidExportPayload? =
      switch format {
      case .svg:
        MermaidExporter.svgPayload(
          for: diagram, colorScheme: colorScheme, contrast: contrast, dynamicTypeSize: dynamicTypeSize)
      case .png:
        MermaidExporter.pngPayload(
          for: diagram, colorScheme: colorScheme, contrast: contrast, dynamicTypeSize: dynamicTypeSize)
      }
    guard let payload else {
      announceStatus(format == .svg ? words.shareSvgFailed : words.sharePngFailed, stands: statusStands)
      return
    }
    if let customShare = actions.share {
      customShare(payload) { [weak self] outcome in
        self?.handleShareOutcome(outcome, format: format, words: words, statusStands: statusStands)
      }
      return
    }
    do {
      preparedShare?.cleanup()
      preparedShare = try MermaidPreparedShare.writeTemporaryFile(for: payload)
    } catch {
      announceStatus(words.shareFailed, stands: statusStands)
    }
  }

  func handleShareOutcome(
    _ outcome: MermaidShareOutcome, format: MermaidShareFormat, words: MermaidWords, statusStands: Duration
  ) {
    switch outcome {
    case .completed:
      announceStatus(format == .svg ? words.sharedSvg : words.sharedPng, stands: statusStands)
    case .cancelled:
      break
    case .failed:
      announceStatus(words.shareFailed, stands: statusStands)
    }
  }

  func announceStatus(_ message: String, stands: Duration) {
    statusMessage = message
    UIAccessibility.post(notification: .announcement, argument: message)
    statusTask?.cancel()
    statusTask = Task { @MainActor [weak self] in
      try? await Task.sleep(for: stands)
      guard !Task.isCancelled else { return }
      self?.statusMessage = nil
    }
  }

  func cancel() {
    statusTask?.cancel()
    statusTask = nil
    preparedShare?.cleanup()
    preparedShare = nil
  }
}

/// Injectable side-effect hooks for Mermaid copy, share, and accessibility focus restoration. Production uses `.live`
/// (`UIPasteboard.general`, `UIActivityViewController`, and `UIAccessibility.post`); tests may override any hook.
struct MermaidActionHandlers: Sendable {
  var copyText: @MainActor @Sendable (String) -> Void
  var copyPNG: @MainActor @Sendable (Data) -> Void
  /// When `nil`, views present the real `MermaidShareSheet` (`UIActivityViewController`).
  var share: (@MainActor @Sendable (MermaidExportPayload, @escaping @MainActor (MermaidShareOutcome) -> Void) -> Void)?
  /// Optional observer invoked alongside `UIAccessibility.post` when focus returns to an inline diagram control.
  var restoreFocus: (@MainActor @Sendable (String, Any?) -> Void)?

  static let live = MermaidActionHandlers(
    copyText: { text in
      UIPasteboard.general.string = text
    },
    copyPNG: { pngData in
      MermaidExporter.copyPNGData(pngData, to: .general)
    },
    share: nil,
    restoreFocus: nil
  )
}

extension EnvironmentValues {
  @Entry var mermaidActions: MermaidActionHandlers = .live
  @Entry public var mermaidStatusStands: Duration = .seconds(2.5)
}
