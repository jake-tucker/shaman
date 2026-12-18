import Foundation
import LinkPresentation
import ShamanCore
import Testing
import UIKit
import UniformTypeIdentifiers

@testable import ShamanUI

private func makeValidPNG(width: Int = 32, height: Int = 24, color: UIColor = .systemBlue) -> Data {
  let format = UIGraphicsImageRendererFormat()
  format.scale = 1
  let renderer = UIGraphicsImageRenderer(size: CGSize(width: width, height: height), format: format)
  return renderer.pngData { context in
    color.setFill()
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
  }
}

private func waitForCondition(
  timeout: Duration = .seconds(3),
  pollInterval: Duration = .milliseconds(10),
  _ predicate: @MainActor () -> Bool
) async throws -> Bool {
  let deadline = ContinuousClock.now + timeout
  while ContinuousClock.now < deadline {
    if await predicate() { return true }
    try await Task.sleep(for: pollInterval)
  }
  return await predicate()
}

@Suite("Visual export payloads, filenames, temp cleanup, gating, and capture fallback")
@MainActor
struct VisualExportTests {
  private let samplePreview = prepareVisualPreview(
    visualId: "vis_share_1",
    title: "Gateway Latency & Errors / Q4",
    description: "Regional P50/P95 latency.",
    viewportWidth: 800,
    contentWidth: 800,
    contentHeight: 500,
    capturedHeight: 500,
    truncated: false)

  @Test func filenamesSanitizeTitlesAndUnsafePathSegments() {
    #expect(samplePreview.htmlFilename == "gateway-latency-errors-q4.html")
    #expect(samplePreview.pngFilename == "gateway-latency-errors-q4.png")
    #expect(visualExportFilename(title: "../../../etc/passwd") == "etc-passwd.html")
    #expect(visualSnapshotFilename(title: "../../../etc/passwd") == "etc-passwd.png")
    #expect(visualExportFilename(title: "CON") == "visual.html")
    #expect(visualSnapshotFilename(title: "CON") == "visual.png")
    #expect(visualExportFilename(title: "!!!") == "visual.html")
    #expect(visualSnapshotFilename(title: "!!!") == "visual.png")

    // Defense-in-depth filename guard in Swift rejects traversal or path separators.
    #expect(VisualExporter.safeFilename("../escape.html", fallback: "visual.html") == "visual.html")
    #expect(VisualExporter.safeFilename("a/b.png", fallback: "visual.png") == "visual.png")
    #expect(VisualExporter.safeFilename("a\\b.png", fallback: "visual.png") == "visual.png")
    #expect(VisualExporter.safeFilename("..", fallback: "visual.html") == "visual.html")
    #expect(VisualExporter.safeFilename("ok-chart.html", fallback: "visual.html") == "ok-chart.html")
  }

  @Test func exportPayloadsValidateHTMLAndPNGAndRejectInvalidBytes() {
    let htmlBytes = Data("<!doctype html><html><body><p>Offline</p></body></html>".utf8)
    let htmlPayload = VisualExporter.htmlPayload(
      for: samplePreview,
      payload: VisualPayload(mimeType: "text/html; charset=utf-8", bytes: htmlBytes))
    #expect(htmlPayload?.format == .html)
    #expect(htmlPayload?.contentType == .html)
    #expect(htmlPayload?.filename == "gateway-latency-errors-q4.html")
    #expect(htmlPayload?.data == htmlBytes)

    // Empty and invalid UTF-8 HTML payloads are rejected.
    #expect(
      VisualExporter.htmlPayload(
        for: samplePreview,
        payload: VisualPayload(mimeType: "text/html; charset=utf-8", bytes: Data())) == nil)
    #expect(
      VisualExporter.htmlPayload(
        for: samplePreview,
        payload: VisualPayload(mimeType: "text/html; charset=utf-8", bytes: Data([0xFF, 0xFE, 0xFD]))) == nil)

    // Valid PNG succeeds; non-PNG or truncated bytes are rejected.
    let validPNG = makeValidPNG()
    let pngPayload = VisualExporter.pngPayload(for: samplePreview, pngData: validPNG)
    #expect(pngPayload?.format == .png)
    #expect(pngPayload?.contentType == .png)
    #expect(pngPayload?.filename == "gateway-latency-errors-q4.png")
    #expect(pngPayload?.data == validPNG)

    #expect(VisualExporter.pngPayload(for: samplePreview, pngData: Data("not-a-png".utf8)) == nil)
    #expect(VisualExporter.pngPayload(for: samplePreview, pngData: Data([0x89, 0x50, 0x4E, 0x47])) == nil)
  }

  @Test func temporaryFilesCleanUpOnCompletionCancelSwipeDismissAndDeinit() throws {
    let words = visualWords()
    let htmlBytes = Data("<!doctype html><p>Standalone</p>".utf8)
    let htmlPayload = try #require(
      VisualExporter.htmlPayload(
        for: samplePreview,
        payload: VisualPayload(mimeType: "text/html; charset=utf-8", bytes: htmlBytes)))

    // 1. Completion cleans up temp file and directory.
    let completedShare = try VisualPreparedShare.writeTemporaryFile(for: htmlPayload)
    #expect(completedShare.fileURL.lastPathComponent == "gateway-latency-errors-q4.html")
    #expect(FileManager.default.fileExists(atPath: completedShare.fileURL.path))
    let session = VisualActionSession()
    session.preparedShare = completedShare
    session.handleShareOutcome(.completed(activityType: nil), format: .html, words: words, statusStands: .seconds(5))
    #expect(session.preparedShare == nil)
    #expect(!FileManager.default.fileExists(atPath: completedShare.directoryURL.path))
    #expect(session.statusMessage == words.sharedHtml)

    // 2. Cancellation cleans up without announcing an error.
    let cancelledShare = try VisualPreparedShare.writeTemporaryFile(for: htmlPayload)
    #expect(FileManager.default.fileExists(atPath: cancelledShare.fileURL.path))
    session.dismissStatus()
    session.preparedShare = cancelledShare
    session.handleShareOutcome(.cancelled, format: .html, words: words, statusStands: .seconds(5))
    #expect(!FileManager.default.fileExists(atPath: cancelledShare.directoryURL.path))
    #expect(session.statusMessage == nil)

    // 3. Swipe-dismiss (dismantleUIViewController -> Coordinator.finishIfNeeded) cleans up idempotently.
    let swipedShare = try VisualPreparedShare.writeTemporaryFile(for: htmlPayload)
    #expect(FileManager.default.fileExists(atPath: swipedShare.fileURL.path))
    var outcomes: [VisualShareOutcome] = []
    let coordinator = VisualShareSheet.Coordinator(prepared: swipedShare) { outcome in
      outcomes.append(outcome)
    }
    coordinator.finishIfNeeded()
    coordinator.finishIfNeeded()
    #expect(outcomes == [.cancelled])
    #expect(!FileManager.default.fileExists(atPath: swipedShare.directoryURL.path))

    // 4. Deallocation removes temporary files even if no handler ran.
    var deinitDirectory: URL?
    do {
      let scoped = try VisualPreparedShare.writeTemporaryFile(for: htmlPayload)
      deinitDirectory = scoped.directoryURL
      #expect(FileManager.default.fileExists(atPath: scoped.fileURL.path))
    }
    if let deinitDirectory {
      #expect(!FileManager.default.fileExists(atPath: deinitDirectory.path))
    }
  }

  @Test func itemSourceExposesTypedFileURLTitleAndPNGPreviewMetadata() throws {
    let validPNG = makeValidPNG()
    let pngPayload = try #require(VisualExporter.pngPayload(for: samplePreview, pngData: validPNG))
    let prepared = try VisualPreparedShare.writeTemporaryFile(for: pngPayload)
    defer { prepared.cleanup() }

    let source = VisualShareItemSource(prepared: prepared)
    let controller = UIActivityViewController(activityItems: [source], applicationActivities: nil)
    #expect((source.activityViewControllerPlaceholderItem(controller) as? URL) == prepared.fileURL)
    #expect((source.activityViewController(controller, itemForActivityType: nil) as? URL) == prepared.fileURL)
    #expect(source.activityViewController(controller, subjectForActivityType: nil) == samplePreview.title)
    #expect(source.activityViewController(controller, dataTypeIdentifierForActivityType: nil) == UTType.png.identifier)
    let metadata = source.activityViewControllerLinkMetadata(controller)
    #expect(metadata?.title == "gateway-latency-errors-q4.png")
    #expect(metadata?.originalURL == prepared.fileURL)
    #expect(metadata?.imageProvider != nil)
  }

  @Test func liveSnapshotActionGatingOmitsActionsForStaticStillUnactivatedLoadingAndFailedStates() async throws {
    let key = VisualInstanceKey(sessionKey: "s1", originID: "o1", visualID: samplePreview.visualId)

    // Static mode never offers live snapshot actions.
    let staticStore = VisualLiveStore(displayMode: .static)
    staticStore.markInlineVisible(key)
    #expect(!staticStore.canCaptureLiveSnapshot(for: key, expanded: false))
    #expect(!staticStore.canCaptureLiveSnapshot(for: key, expanded: true))

    // On-demand unactivated never offers live snapshot actions.
    let onDemandStore = VisualLiveStore(displayMode: .onDemand)
    onDemandStore.markInlineVisible(key)
    #expect(!onDemandStore.canCaptureLiveSnapshot(for: key, expanded: false))

    // Interactive mode while loading or failed never offers live snapshot actions.
    let failingStore = VisualLiveStore(displayMode: .interactive)
    failingStore.registerSession("s1") { _ async throws(VisualFetchError) in
      throw .Unreachable(message: visualErrorWords().unreachable)
    }
    failingStore.markInlineVisible(key)
    let failed = try await waitForCondition {
      if case .failed = failingStore.stage(for: key) { return true }
      return false
    }
    #expect(failed)
    #expect(!failingStore.canCaptureLiveSnapshot(for: key, expanded: false))
    #expect(await failingStore.captureLivePNG(for: key, expanded: false) == nil)

    // Switching to still explicitly disables live snapshot actions.
    let stillStore = VisualLiveStore(displayMode: .interactive)
    stillStore.markInlineVisible(key)
    stillStore.showStill(key)
    #expect(!stillStore.canCaptureLiveSnapshot(for: key, expanded: false))
    #expect(!stillStore.canCaptureLiveSnapshot(for: key, expanded: true))
  }

  @Test func shareHTMLFetchesOverPairingAndSurfacesCoreErrorsCleanly() async throws {
    let words = visualWords()
    let session = VisualActionSession()
    let standaloneBytes = Data(
      "<!doctype html><html><body><iframe sandbox=\"allow-scripts\"></iframe></body></html>".utf8)
    var sharedPayloads: [VisualExportPayload] = []

    let handlers = VisualActionHandlers(
      share: { payload, completion in
        sharedPayloads.append(payload)
        completion(.completed(activityType: nil))
      })

    session.shareHTML(
      preview: samplePreview,
      exportFetcher: { requestedID async throws(VisualFetchError) in
        #expect(requestedID == "vis_share_1")
        return VisualPayload(mimeType: "text/html; charset=utf-8", bytes: standaloneBytes)
      },
      actions: handlers,
      words: words,
      statusStands: .seconds(5))

    let shared = try await waitForCondition { !sharedPayloads.isEmpty && !session.isBusy }
    #expect(shared)
    #expect(sharedPayloads.count == 1)
    #expect(sharedPayloads[0].format == .html)
    #expect(sharedPayloads[0].filename == "gateway-latency-errors-q4.html")
    #expect(sharedPayloads[0].contentType == .html)
    #expect(sharedPayloads[0].data == standaloneBytes)
    #expect(session.statusMessage == words.sharedHtml)

    // Core refusal errors (forbidden, older server, unreachable) surface verbatim without losing wording.
    let errors = visualErrorWords()
    for fetchError in [
      VisualFetchError.Forbidden(message: errors.forbidden),
      VisualFetchError.Behind(message: errors.serverTooOld),
      VisualFetchError.Unreachable(message: errors.unreachable),
      VisualFetchError.NotFound(message: errors.notFound),
    ] {
      session.shareHTML(
        preview: samplePreview,
        exportFetcher: { _ async throws(VisualFetchError) in throw fetchError },
        actions: handlers,
        words: words,
        statusStands: .seconds(5))
      let surfaced = try await waitForCondition { !session.isBusy && session.statusMessage == fetchError.message }
      #expect(surfaced)
      #expect(session.statusKind == .info)
    }
  }

  @Test func captureFailureNeverSubstitutesStoredStillAndOffersDirectHTMLFallback() async throws {
    let words = visualWords()
    let liveStore = VisualLiveStore(displayMode: .interactive)
    let key = VisualInstanceKey(sessionKey: "s1", originID: "o1", visualID: samplePreview.visualId)

    // Load a real stored still to prove capture failure NEVER substitutes it!
    let storedStillPNG = makeValidPNG(width: 64, height: 64, color: .systemRed)
    let stillStore = VisualStillStore { _ async throws(VisualFetchError) in
      VisualPayload(mimeType: "image/png", bytes: storedStillPNG)
    }
    stillStore.loadIfNeeded(samplePreview.visualId)
    let stillLoaded = try await waitForCondition {
      if case .loaded = stillStore.entry(for: samplePreview.visualId) { return true }
      return false
    }
    #expect(stillLoaded)

    var copiedImages: [Data] = []
    var sharedPayloads: [VisualExportPayload] = []
    var handlers = VisualActionHandlers(
      copyPNG: { data in copiedImages.append(data) },
      share: { payload, completion in
        sharedPayloads.append(payload)
        completion(.completed(activityType: nil))
      })
    handlers.canCaptureLive = { _, _ in true }
    handlers.captureLivePNG = { _, _ in nil }

    let session = VisualActionSession()

    // 1. Copy image failure -> never copies storedStillPNG, sets .captureFailed with core failure copy.
    session.copyLiveImage(
      preview: samplePreview,
      liveStore: liveStore,
      liveKey: key,
      expanded: false,
      actions: handlers,
      words: words,
      statusStands: .seconds(5))

    let copyFailed = try await waitForCondition { !session.isBusy && session.statusKind == .captureFailed }
    #expect(copyFailed)
    #expect(copiedImages.isEmpty, "must never substitute the stored still when live capture fails")
    #expect(sharedPayloads.isEmpty)
    #expect(session.statusMessage == words.captureImageFailed)

    // 2. Share PNG failure -> never shares storedStillPNG, sets .captureFailed.
    session.shareLivePNG(
      preview: samplePreview,
      liveStore: liveStore,
      liveKey: key,
      expanded: true,
      actions: handlers,
      words: words,
      statusStands: .seconds(5))

    let shareFailed = try await waitForCondition { !session.isBusy && session.statusKind == .captureFailed }
    #expect(shareFailed)
    #expect(sharedPayloads.isEmpty, "must never share the stored still when live capture fails")
    #expect(session.statusMessage == words.captureImageFailed)

    // 3. Direct HTML fallback from the failure state fetches and shares the standalone HTML cleanly.
    let standaloneBytes = Data("<!doctype html><p>Fallback export</p>".utf8)
    session.shareHTML(
      preview: samplePreview,
      exportFetcher: { _ async throws(VisualFetchError) in
        VisualPayload(mimeType: "text/html; charset=utf-8", bytes: standaloneBytes)
      },
      actions: handlers,
      words: words,
      statusStands: .seconds(5))

    let fallbackShared = try await waitForCondition { !session.isBusy && sharedPayloads.count == 1 }
    #expect(fallbackShared)
    #expect(sharedPayloads[0].format == .html)
    #expect(sharedPayloads[0].data == standaloneBytes)
    #expect(session.statusKind == .info)
    #expect(session.statusMessage == words.sharedHtml)
  }

  @Test func livePNGCopyAndShareDeliverCapturedBytesAndClearAfterInjectableDuration() async throws {
    let words = visualWords()
    let liveStore = VisualLiveStore(displayMode: .interactive)
    let key = VisualInstanceKey(sessionKey: "s1", originID: "o1", visualID: samplePreview.visualId)
    let livePNG = makeValidPNG(width: 120, height: 80, color: .systemGreen)

    var copied: [Data] = []
    var shared: [VisualExportPayload] = []
    var handlers = VisualActionHandlers(
      copyPNG: { copied.append($0) },
      share: { payload, done in
        shared.append(payload)
        done(.completed(activityType: nil))
      })
    handlers.canCaptureLive = { _, _ in true }
    handlers.captureLivePNG = { _, _ in livePNG }

    let session = VisualActionSession()
    session.copyLiveImage(
      preview: samplePreview,
      liveStore: liveStore,
      liveKey: key,
      expanded: true,
      actions: handlers,
      words: words,
      statusStands: .milliseconds(80))

    let didCopy = try await waitForCondition { !session.isBusy && copied.count == 1 }
    #expect(didCopy)
    #expect(copied[0] == livePNG)
    #expect(session.statusMessage == words.copiedImage)

    // Injectable short duration clears status deterministically without long sleeps.
    let cleared = try await waitForCondition(timeout: .seconds(2)) { session.statusMessage == nil }
    #expect(cleared)

    session.shareLivePNG(
      preview: samplePreview,
      liveStore: liveStore,
      liveKey: key,
      expanded: false,
      actions: handlers,
      words: words,
      statusStands: .seconds(5))

    let didShare = try await waitForCondition { !session.isBusy && shared.count == 1 }
    #expect(didShare)
    #expect(shared[0].format == .png)
    #expect(shared[0].contentType == .png)
    #expect(shared[0].filename == "gateway-latency-errors-q4.png")
    #expect(shared[0].data == livePNG)
    #expect(session.statusMessage == words.sharedPng)
  }
}
