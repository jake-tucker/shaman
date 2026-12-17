import Foundation
import ShamanCore
import Synchronization
import Testing
import UIKit

@testable import ShamanUI

@MainActor
private func waitUntil(
  timeout: Duration = .seconds(3),
  pollInterval: Duration = .milliseconds(10),
  _ condition: () -> Bool
) async throws -> Bool {
  let deadline = ContinuousClock.now + timeout
  while ContinuousClock.now < deadline {
    if condition() { return true }
    try await Task.sleep(for: pollInterval)
  }
  return condition()
}

private func makeSamplePNG(width: Int = 64, height: Int = 40) -> Data {
  let format = UIGraphicsImageRendererFormat()
  format.scale = 1
  let renderer = UIGraphicsImageRenderer(size: CGSize(width: width, height: height), format: format)
  return renderer.pngData { context in
    UIColor.systemBlue.setFill()
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
  }
}

@Suite("Visual previews and bounded still store")
@MainActor
struct VisualPreviewTests {
  @Test("Store deduplicates concurrent loads and caches decoded stills")
  func deduplicatesAndCaches() async throws {
    let fetchCount = Atomic<Int>(0)
    let png = makeSamplePNG()
    let store = VisualStillStore { _ in
      fetchCount.add(1, ordering: .relaxed)
      try? await Task.sleep(for: .milliseconds(25))
      return VisualPayload(mimeType: "image/png", bytes: png)
    }

    store.loadIfNeeded("v-1")
    store.loadIfNeeded("v-1")
    store.loadIfNeeded("v-1")

    let loaded = try await waitUntil {
      if case .loaded = store.entry(for: "v-1") { return true }
      return false
    }
    #expect(loaded)
    #expect(fetchCount.load(ordering: .relaxed) == 1)

    // Subsequent loadIfNeeded uses the cached entry without refetching.
    store.loadIfNeeded("v-1")
    #expect(fetchCount.load(ordering: .relaxed) == 1)
  }

  @Test("Store bounds concurrent fetches and evicts oldest cached stills past limit")
  func boundsConcurrencyAndCache() async throws {
    let active = Atomic<Int>(0)
    let peak = Atomic<Int>(0)
    let png = makeSamplePNG()

    let store = VisualStillStore(maxConcurrentFetches: 2, maxCachedEntries: 2) { _ in
      let current = active.add(1, ordering: .relaxed).newValue
      var observed = peak.load(ordering: .relaxed)
      while current > observed {
        if peak.compareExchange(expected: observed, desired: current, ordering: .relaxed).exchanged {
          break
        }
        observed = peak.load(ordering: .relaxed)
      }
      try? await Task.sleep(for: .milliseconds(30))
      active.add(-1, ordering: .relaxed)
      return VisualPayload(mimeType: "image/png", bytes: png)
    }

    for id in ["v-1", "v-2", "v-3", "v-4"] {
      store.loadIfNeeded(id)
    }

    let done = try await waitUntil {
      if case .loaded = store.entry(for: "v-4") { return true }
      return false
    }
    #expect(done)
    #expect(peak.load(ordering: .relaxed) <= 2, "concurrent fetches must stay bounded at 2")
    #expect(store.entry(for: "v-1") == .idle, "oldest cached entry should be evicted beyond maxCachedEntries")
    #expect(store.entry(for: "v-2") == .idle, "second oldest cached entry should be evicted beyond maxCachedEntries")
    if case .loaded = store.entry(for: "v-3") {
      // Expected retained.
    } else {
      Issue.record("expected v-3 to remain cached")
    }
  }

  @Test("Store retries transient unreachable and paused forbidden failures without retrying permanent errors")
  func retriesRecoverableFailuresOnly() async throws {
    let attempts = Mutex<[String: Int]>([:])
    let png = makeSamplePNG()
    let store = VisualStillStore { (visualID: String) async throws(VisualFetchError) in
      let attempt = attempts.withLock { counts in
        let next = (counts[visualID] ?? 0) + 1
        counts[visualID] = next
        return next
      }
      switch visualID {
      case "v-unreachable":
        if attempt == 1 { throw .Unreachable(message: "That server did not answer") }
        return VisualPayload(mimeType: "image/png", bytes: png)
      case "v-forbidden":
        if attempt == 1 { throw .Forbidden(message: "Your access to this server is paused") }
        return VisualPayload(mimeType: "image/png", bytes: png)
      case "v-behind":
        throw .Behind(message: "Update that server to read visual previews")
      case "v-missing":
        throw .NotFound(message: "That visual is no longer available")
      default:
        throw .TooLarge(message: "That visual preview is too large")
      }
    }

    for id in ["v-unreachable", "v-forbidden", "v-behind", "v-missing", "v-large"] {
      store.loadIfNeeded(id)
    }

    let settled = try await waitUntil {
      if case .failed(.Unreachable) = store.entry(for: "v-unreachable"),
        case .failed(.Forbidden) = store.entry(for: "v-forbidden"),
        case .failed(.Behind) = store.entry(for: "v-behind"),
        case .failed(.NotFound) = store.entry(for: "v-missing"),
        case .failed(.TooLarge) = store.entry(for: "v-large")
      {
        return true
      }
      return false
    }
    #expect(settled)

    // Reconnect retries transient Unreachable only.
    store.retryTransientFailures()
    let recoveredUnreachable = try await waitUntil {
      if case .loaded = store.entry(for: "v-unreachable") { return true }
      return false
    }
    #expect(recoveredUnreachable)
    #expect(attempts.withLock { $0["v-forbidden"] } == 1)
    #expect(attempts.withLock { $0["v-behind"] } == 1)
    #expect(attempts.withLock { $0["v-missing"] } == 1)
    #expect(attempts.withLock { $0["v-large"] } == 1)

    // Access resume retries Forbidden only.
    store.retryForbiddenFailures()
    let recoveredForbidden = try await waitUntil {
      if case .loaded = store.entry(for: "v-forbidden") { return true }
      return false
    }
    #expect(recoveredForbidden)
    #expect(attempts.withLock { $0["v-behind"] } == 1)
    #expect(attempts.withLock { $0["v-missing"] } == 1)
    #expect(attempts.withLock { $0["v-large"] } == 1)
  }

  @Test("Store reports core wording for corrupt image payloads and cancels cleanly on close")
  func decodeFailureAndCancellation() async throws {
    let corruptStore = VisualStillStore { _ in
      VisualPayload(mimeType: "image/png", bytes: Data("not-a-png".utf8))
    }
    corruptStore.loadIfNeeded("v-bad")
    let failed = try await waitUntil {
      if case .decodeFailed(let message) = corruptStore.entry(for: "v-bad") {
        return message == visualWords().unreadableImage
      }
      return false
    }
    #expect(failed)

    let cancelled = Atomic<Bool>(false)
    let hangingStore = VisualStillStore { (_: String) async throws(VisualFetchError) in
      do {
        try await Task.sleep(for: .seconds(30))
      } catch {
        cancelled.store(true, ordering: .relaxed)
      }
      throw .Unreachable(message: "Cancelled")
    }
    hangingStore.loadIfNeeded("v-hang")
    try await Task.sleep(for: .milliseconds(20))
    hangingStore.cancelAll()
    let sawCancel = try await waitUntil { cancelled.load(ordering: .relaxed) }
    #expect(sawCancel)
  }

  @Test("VisualPreviewLayout clamps extreme aspect ratios, narrow widths, and compact landscape height")
  func layoutClamping() {
    let wide = prepareVisualPreview(
      visualId: "v-wide", title: "Wide", description: "Wide chart",
      viewportWidth: 2000, contentWidth: 2000, contentHeight: 200, capturedHeight: 200, truncated: false)
    let tall = prepareVisualPreview(
      visualId: "v-tall", title: "Tall", description: "Tall report",
      viewportWidth: 400, contentWidth: 400, contentHeight: 3000, capturedHeight: 2400, truncated: true)
    let unknown = prepareVisualPreview(
      visualId: "v-zero", title: "Unknown", description: "No dimensions",
      viewportWidth: 0, contentWidth: 0, contentHeight: 0, capturedHeight: 0, truncated: false)

    #expect(VisualPreviewLayout.aspectRatio(for: wide) == 3.0)
    #expect(VisualPreviewLayout.aspectRatio(for: tall) == 0.45)
    #expect(VisualPreviewLayout.aspectRatio(for: unknown) == VisualPreviewLayout.defaultAspectRatio)

    // Narrow 296pt phone stage keeps tall visuals capped cleanly and wide visuals above minimum height.
    let tallPortrait = VisualPreviewLayout.stageHeight(for: tall, availableWidth: 296, compactVertical: false)
    let tallLandscape = VisualPreviewLayout.stageHeight(for: tall, availableWidth: 296, compactVertical: true)
    let widePortrait = VisualPreviewLayout.stageHeight(for: wide, availableWidth: 296, compactVertical: false)

    #expect(tallPortrait == VisualPreviewLayout.portraitMaxStageHeight)
    #expect(tallLandscape == VisualPreviewLayout.compactVerticalMaxStageHeight)
    #expect(widePortrait == VisualPreviewLayout.minStageHeight)
  }

  @Test("VisualViewerCoordinator schedules VoiceOver focus restoration on cover dismissal")
  func coordinatorFocusReturn() {
    let coordinator = VisualViewerCoordinator()
    let store = VisualStillStore { _ in
      VisualPayload(mimeType: "image/png", bytes: makeSamplePNG())
    }
    let preview = FakeConversation.placedVisualPreview

    coordinator.open(originID: "message:answer#visual:visual-placed#0", preview: preview, stillStore: store)
    #expect(coordinator.presented?.originID == "message:answer#visual:visual-placed#0")
    #expect(coordinator.focusRequest == nil)

    coordinator.dismiss()
    #expect(coordinator.presented == nil)
    #expect(coordinator.focusRequest == nil)

    coordinator.handleCoverDismissed()
    let request = coordinator.focusRequest
    #expect(request?.targetID == "message:answer#visual:visual-placed#0")

    if let request {
      coordinator.consumeFocusRequest(request)
    }
    #expect(coordinator.focusRequest == nil)
  }

  @Test("FakeCore visuals scenario serves placed, retryable, and Turn-work visuals with accurate error classification")
  func fakeVisualsScenario() async throws {
    let core = FakeCore(.visuals)
    let window = core.window(kept: nil)
    let opened = window.openSession(FakeConversation.visualSessionID)
    defer { opened.close() }

    let summary = try await opened.visualSummary(FakeConversation.placedVisualID)
    #expect(summary.title == FakeConversation.placedVisualPreview.title)

    let still = try await opened.visualStill(FakeConversation.placedVisualID)
    #expect(still.mimeType == "image/png")
    #expect(UIImage(data: still.bytes) != nil)

    // Retry visual fails transiently once, then succeeds on retry.
    do {
      _ = try await opened.visualStill(FakeConversation.retryVisualID)
      Issue.record("expected initial retryVisualID fetch to fail transiently")
    } catch {
      #expect(error.isTransient)
      #expect(error.canRetry)
    }
    let retried = try await opened.visualStill(FakeConversation.retryVisualID)
    #expect(UIImage(data: retried.bytes) != nil)

    // Deterministic non-retryable errors preserve classification.
    for (id, expectedRetry) in [
      ("visual-forbidden", false),
      ("visual-behind", false),
      ("visual-too-large", false),
      ("visual-missing", false),
    ] {
      do {
        _ = try await opened.visualStill(id)
        Issue.record("expected \(id) to throw")
      } catch {
        #expect(error.canRetry == expectedRetry, "unexpected canRetry for \(id)")
        #expect(!error.message.isEmpty)
      }
    }
  }
}
