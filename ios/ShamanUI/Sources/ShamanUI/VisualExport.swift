import Foundation
import LinkPresentation
import ShamanCore
import SwiftUI
import UIKit
import UniformTypeIdentifiers
import os

/// Authorized Pairing fetcher for a published visual's immutable standalone offline HTML export.
public typealias VisualExportFetcher = @Sendable (String) async throws(VisualFetchError) -> VisualPayload

/// Supported share payload formats for published HTML visuals.
public enum VisualShareFormat: String, Sendable, Equatable {
  case html
  case png
}

/// Prepared payload ready to hand to the native iOS share sheet or pasteboard.
public struct VisualExportPayload: Sendable, Equatable, Identifiable {
  public let id: UUID
  public let format: VisualShareFormat
  public let filename: String
  public let contentType: UTType
  public let data: Data
  public let title: String

  public init(
    id: UUID = UUID(),
    format: VisualShareFormat,
    filename: String,
    contentType: UTType,
    data: Data,
    title: String
  ) {
    self.id = id
    self.format = format
    self.filename = filename
    self.contentType = contentType
    self.data = data
    self.title = title
  }
}

/// Result of presenting a native share sheet for a visual payload.
public enum VisualShareOutcome: Equatable, Sendable {
  case completed(activityType: String?)
  case cancelled
  case failed(message: String)
}

/// Builds validated share payloads for standalone HTML exports and live PNG snapshots using core-authored filenames.
public enum VisualExporter {
  /// Validates a fetched standalone HTML export payload as non-empty UTF-8 and wraps it with its safe `.html` filename.
  public static func htmlPayload(for preview: VisualPreview, payload: VisualPayload) -> VisualExportPayload? {
    let data = Data(payload.bytes)
    guard !data.isEmpty, String(data: data, encoding: .utf8) != nil else { return nil }
    let filename = safeFilename(
      preview.htmlFilename,
      fallback: visualExportFilename(title: preview.title))
    return VisualExportPayload(
      format: .html,
      filename: filename,
      contentType: .html,
      data: data,
      title: preview.title)
  }

  /// Validates a live viewport PNG snapshot and wraps it with its safe `.png` filename.
  public static func pngPayload(for preview: VisualPreview, pngData: Data) -> VisualExportPayload? {
    guard VisualSnapshotValidation.isValidPNG(pngData) else { return nil }
    let filename = safeFilename(
      preview.pngFilename,
      fallback: visualSnapshotFilename(title: preview.title))
    return VisualExportPayload(
      format: .png,
      filename: filename,
      contentType: .png,
      data: pngData,
      title: preview.title)
  }

  /// Defense-in-depth filename check ensuring no path separators or traversal segments reach temporary file creation.
  public static func safeFilename(_ candidate: String, fallback: String) -> String {
    let trimmed = candidate.trimmingCharacters(in: .whitespacesAndNewlines)
    if trimmed.isEmpty
      || trimmed == "."
      || trimmed == ".."
      || trimmed.contains("/")
      || trimmed.contains("\\")
      || trimmed.contains("\0")
    {
      return fallback
    }
    return trimmed
  }
}

/// Materializes an export payload as a temporary file in a uniquely scoped directory and removes it idempotently on
/// completion, cancellation, swipe-dismiss, or deallocation.
public final class VisualPreparedShare: Identifiable, @unchecked Sendable {
  public let id: UUID
  public let payload: VisualExportPayload
  public let directoryURL: URL
  public let fileURL: URL
  private let cleanedUp = OSAllocatedUnfairLock(initialState: false)

  private init(payload: VisualExportPayload, directoryURL: URL, fileURL: URL) {
    self.id = payload.id
    self.payload = payload
    self.directoryURL = directoryURL
    self.fileURL = fileURL
  }

  public static func writeTemporaryFile(
    for payload: VisualExportPayload,
    baseDirectory: URL = FileManager.default.temporaryDirectory
  ) throws -> VisualPreparedShare {
    let fallback = payload.format == .html ? "visual.html" : "visual.png"
    let filename = VisualExporter.safeFilename(payload.filename, fallback: fallback)
    let directory = baseDirectory.appendingPathComponent("shaman-visual-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    let file = directory.appendingPathComponent(filename, isDirectory: false)
    do {
      try payload.data.write(to: file, options: .atomic)
    } catch {
      try? FileManager.default.removeItem(at: directory)
      throw error
    }
    return VisualPreparedShare(payload: payload, directoryURL: directory, fileURL: file)
  }

  public func cleanup() {
    let shouldDelete = cleanedUp.withLock { already in
      if already { return false }
      already = true
      return true
    }
    guard shouldDelete else { return }
    try? FileManager.default.removeItem(at: directoryURL)
  }

  deinit {
    cleanup()
  }
}

/// Supplies typed file URL, UTType, title, and share-sheet preview metadata to `UIActivityViewController`.
public final class VisualShareItemSource: NSObject, UIActivityItemSource {
  public let prepared: VisualPreparedShare

  public init(prepared: VisualPreparedShare) {
    self.prepared = prepared
    super.init()
  }

  public func activityViewControllerPlaceholderItem(_ activityViewController: UIActivityViewController) -> Any {
    prepared.fileURL
  }

  public func activityViewController(
    _ activityViewController: UIActivityViewController,
    itemForActivityType activityType: UIActivity.ActivityType?
  ) -> Any? {
    prepared.fileURL
  }

  public func activityViewController(
    _ activityViewController: UIActivityViewController,
    subjectForActivityType activityType: UIActivity.ActivityType?
  ) -> String {
    prepared.payload.title
  }

  public func activityViewController(
    _ activityViewController: UIActivityViewController,
    dataTypeIdentifierForActivityType activityType: UIActivity.ActivityType?
  ) -> String {
    prepared.payload.contentType.identifier
  }

  public func activityViewControllerLinkMetadata(
    _ activityViewController: UIActivityViewController
  ) -> LPLinkMetadata? {
    let metadata = LPLinkMetadata()
    metadata.title = prepared.payload.filename
    metadata.originalURL = prepared.fileURL
    if prepared.payload.format == .png, let image = UIImage(data: prepared.payload.data) {
      metadata.imageProvider = NSItemProvider(object: image)
    }
    return metadata
  }
}

/// Native iOS share sheet bridge presenting a temporary standalone HTML or live PNG file and guaranteeing cleanup on
/// completion, cancellation, error, or interactive swipe dismissal.
struct VisualShareSheet: UIViewControllerRepresentable {
  let prepared: VisualPreparedShare
  let onComplete: @MainActor (VisualShareOutcome) -> Void

  func makeCoordinator() -> Coordinator {
    Coordinator(prepared: prepared, onComplete: onComplete)
  }

  func makeUIViewController(context: Context) -> UIActivityViewController {
    let source = VisualShareItemSource(prepared: prepared)
    let controller = UIActivityViewController(activityItems: [source], applicationActivities: nil)
    let coordinator = context.coordinator
    controller.completionWithItemsHandler = { activityType, completed, _, error in
      let outcome: VisualShareOutcome
      if let error {
        outcome = .failed(message: error.localizedDescription)
      } else if completed {
        outcome = .completed(activityType: activityType?.rawValue)
      } else {
        outcome = .cancelled
      }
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
    return controller
  }

  func updateUIViewController(_ uiViewController: UIActivityViewController, context: Context) {
    if let popover = uiViewController.popoverPresentationController, popover.sourceView == nil {
      popover.sourceView = uiViewController.view
      popover.sourceRect = CGRect(
        x: uiViewController.view.bounds.midX,
        y: uiViewController.view.bounds.midY,
        width: 1,
        height: 1)
    }
  }

  static func dismantleUIViewController(_ uiViewController: UIActivityViewController, coordinator: Coordinator) {
    coordinator.finishIfNeeded()
  }

  @MainActor
  final class Coordinator {
    private let prepared: VisualPreparedShare
    private let onComplete: @MainActor (VisualShareOutcome) -> Void
    private var finished = false

    init(prepared: VisualPreparedShare, onComplete: @escaping @MainActor (VisualShareOutcome) -> Void) {
      self.prepared = prepared
      self.onComplete = onComplete
    }

    func finish(_ outcome: VisualShareOutcome) {
      guard !finished else { return }
      finished = true
      prepared.cleanup()
      onComplete(outcome)
    }

    func finishIfNeeded() {
      finish(.cancelled)
    }
  }
}

/// Injectable visual share/copy/capture handlers so unit and hosted tests verify action gating, payloads, cleanup, and
/// failure fallback deterministically without mutating the global pasteboard or presenting system modals.
public struct VisualActionHandlers: Sendable {
  public var copyPNG: @MainActor @Sendable (Data) -> Void
  public var share:
    (@MainActor @Sendable (VisualExportPayload, @escaping @MainActor (VisualShareOutcome) -> Void) -> Void)?
  public var canCaptureLive: (@MainActor @Sendable (VisualInstanceKey, Bool) -> Bool)?
  public var captureLivePNG: (@MainActor @Sendable (VisualInstanceKey, Bool) async -> Data?)?

  public init(
    copyPNG: @escaping @MainActor @Sendable (Data) -> Void = Self.liveCopyPNG,
    share: (@MainActor @Sendable (VisualExportPayload, @escaping @MainActor (VisualShareOutcome) -> Void) -> Void)? =
      nil,
    canCaptureLive: (@MainActor @Sendable (VisualInstanceKey, Bool) -> Bool)? = nil,
    captureLivePNG: (@MainActor @Sendable (VisualInstanceKey, Bool) async -> Data?)? = nil
  ) {
    self.copyPNG = copyPNG
    self.share = share
    self.canCaptureLive = canCaptureLive
    self.captureLivePNG = captureLivePNG
  }

  public static let live = VisualActionHandlers()

  @MainActor
  public static func liveCopyPNG(_ data: Data) {
    UIPasteboard.general.setItems([[UTType.png.identifier: data]], options: [:])
  }
}

extension EnvironmentValues {
  @Entry public var visualActions: VisualActionHandlers = .live
  @Entry public var visualStatusStands: Duration = .seconds(3.5)
}

/// Coordinates visual sharing and live viewport PNG snapshot actions, busy/status feedback, direct HTML fallback on
/// capture failure, and temporary file cleanup for one visual presentation (inline card or expanded viewer).
@MainActor @Observable
public final class VisualActionSession {
  public enum StatusKind: Equatable, Sendable {
    case info
    case captureFailed
  }

  public private(set) var statusMessage: String?
  public private(set) var statusKind: StatusKind = .info
  public private(set) var busyMessage: String?
  public var preparedShare: VisualPreparedShare?

  public var isBusy: Bool {
    busyMessage != nil
  }

  @ObservationIgnored private var clearTask: Task<Void, Never>?
  @ObservationIgnored private var workTask: Task<Void, Never>?

  public init() {}

  /// Resolves whether live PNG capture actions ("Copy image", "Share PNG") may be offered for `liveKey` in this
  /// presentation (`expanded` vs inline).
  public static func canOfferLiveSnapshot(
    liveStore: VisualLiveStore,
    liveKey: VisualInstanceKey,
    expanded: Bool,
    actions: VisualActionHandlers
  ) -> Bool {
    if let override = actions.canCaptureLive {
      return override(liveKey, expanded)
    }
    return liveStore.canCaptureLiveSnapshot(for: liveKey, expanded: expanded)
  }

  /// Fetches the immutable standalone offline HTML export over the authorized Pairing and presents the native share
  /// sheet with a core-sanitized `.html` filename.
  public func shareHTML(
    preview: VisualPreview,
    exportFetcher: @escaping VisualExportFetcher,
    actions: VisualActionHandlers,
    words: VisualWords,
    statusStands: Duration = .seconds(3.5)
  ) {
    workTask?.cancel()
    clearTask?.cancel()
    statusMessage = nil
    statusKind = .info
    busyMessage = words.preparingHtml

    workTask = Task { @MainActor [weak self] in
      guard let self else { return }
      do throws(VisualFetchError) {
        let fetched = try await exportFetcher(preview.visualId)
        guard !Task.isCancelled else { return }
        self.busyMessage = nil
        guard let payload = VisualExporter.htmlPayload(for: preview, payload: fetched) else {
          self.announce(words.shareHtmlFailed, kind: .info, for: statusStands)
          return
        }
        self.present(payload, actions: actions, words: words, statusStands: statusStands)
      } catch {
        guard !Task.isCancelled else { return }
        self.busyMessage = nil
        self.announce(error.message, kind: .info, for: statusStands)
      }
    }
  }

  /// Captures a PNG snapshot of the current live interactive `WKWebView` viewport and copies it to the pasteboard.
  /// Never substitutes the stored still on failure; instead presents a clear failure message with a direct fallback to
  /// share standalone HTML.
  public func copyLiveImage(
    preview: VisualPreview,
    liveStore: VisualLiveStore,
    liveKey: VisualInstanceKey,
    expanded: Bool,
    actions: VisualActionHandlers,
    words: VisualWords,
    statusStands: Duration = .seconds(3.5)
  ) {
    workTask?.cancel()
    clearTask?.cancel()
    statusMessage = nil
    statusKind = .info
    busyMessage = words.capturingImage

    workTask = Task { @MainActor [weak self] in
      guard let self else { return }
      let captured: Data?
      if let override = actions.captureLivePNG {
        captured = await override(liveKey, expanded)
      } else {
        captured = await liveStore.captureLivePNG(for: liveKey, expanded: expanded)
      }
      guard !Task.isCancelled else { return }
      self.busyMessage = nil
      guard let data = captured, VisualExporter.pngPayload(for: preview, pngData: data) != nil else {
        self.announce(words.captureImageFailed, kind: .captureFailed, for: statusStands)
        return
      }
      actions.copyPNG(data)
      self.announce(words.copiedImage, kind: .info, for: statusStands)
    }
  }

  /// Captures a PNG snapshot of the current live interactive `WKWebView` viewport and shares it as a `.png` file.
  /// Never substitutes the stored still on failure; instead presents a clear failure message with a direct fallback to
  /// share standalone HTML.
  public func shareLivePNG(
    preview: VisualPreview,
    liveStore: VisualLiveStore,
    liveKey: VisualInstanceKey,
    expanded: Bool,
    actions: VisualActionHandlers,
    words: VisualWords,
    statusStands: Duration = .seconds(3.5)
  ) {
    workTask?.cancel()
    clearTask?.cancel()
    statusMessage = nil
    statusKind = .info
    busyMessage = words.capturingImage

    workTask = Task { @MainActor [weak self] in
      guard let self else { return }
      let captured: Data?
      if let override = actions.captureLivePNG {
        captured = await override(liveKey, expanded)
      } else {
        captured = await liveStore.captureLivePNG(for: liveKey, expanded: expanded)
      }
      guard !Task.isCancelled else { return }
      self.busyMessage = nil
      guard let data = captured, let payload = VisualExporter.pngPayload(for: preview, pngData: data) else {
        self.announce(words.captureImageFailed, kind: .captureFailed, for: statusStands)
        return
      }
      self.present(payload, actions: actions, words: words, statusStands: statusStands)
    }
  }

  public func handleShareOutcome(
    _ outcome: VisualShareOutcome,
    format: VisualShareFormat,
    words: VisualWords,
    statusStands: Duration = .seconds(3.5)
  ) {
    if let existing = preparedShare {
      existing.cleanup()
      preparedShare = nil
    }
    switch outcome {
    case .completed:
      let text = format == .html ? words.sharedHtml : words.sharedPng
      announce(text, kind: .info, for: statusStands)
    case .cancelled:
      break
    case .failed:
      announce(words.shareFailed, kind: .info, for: statusStands)
    }
  }

  public func dismissStatus() {
    clearTask?.cancel()
    clearTask = nil
    statusMessage = nil
    statusKind = .info
  }

  public func cancel() {
    workTask?.cancel()
    workTask = nil
    clearTask?.cancel()
    clearTask = nil
    busyMessage = nil
    if let existing = preparedShare {
      existing.cleanup()
      preparedShare = nil
    }
  }

  private func present(
    _ payload: VisualExportPayload,
    actions: VisualActionHandlers,
    words: VisualWords,
    statusStands: Duration
  ) {
    if let handler = actions.share {
      handler(payload) { [weak self] outcome in
        self?.handleShareOutcome(outcome, format: payload.format, words: words, statusStands: statusStands)
      }
      return
    }
    do {
      preparedShare?.cleanup()
      preparedShare = try VisualPreparedShare.writeTemporaryFile(for: payload)
    } catch {
      let message = payload.format == .html ? words.shareHtmlFailed : words.captureImageFailed
      let kind: StatusKind = payload.format == .html ? .info : .captureFailed
      announce(message, kind: kind, for: statusStands)
    }
  }

  private func announce(_ message: String, kind: StatusKind, for duration: Duration) {
    clearTask?.cancel()
    statusMessage = message
    statusKind = kind
    UIAccessibility.post(notification: .announcement, argument: message)
    // Capture-failure messages carry an actionable HTML fallback button; keep them visible until dismissed or acted on
    // when duration is finite only after a longer grace window, or clear cleanly on statusStands when injected in tests.
    let delay = kind == .captureFailed ? duration * 2 : duration
    clearTask = Task { @MainActor [weak self] in
      try? await Task.sleep(for: delay)
      guard !Task.isCancelled else { return }
      self?.statusMessage = nil
      self?.statusKind = .info
    }
  }
}
