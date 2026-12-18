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
        if attempt == 1 { throw .Unreachable(message: visualErrorWords().unreachable) }
        return VisualPayload(mimeType: "image/png", bytes: png)
      case "v-forbidden":
        if attempt == 1 { throw .Forbidden(message: visualErrorWords().forbidden) }
        return VisualPayload(mimeType: "image/png", bytes: png)
      case "v-behind":
        throw .Behind(message: visualErrorWords().serverTooOld)
      case "v-missing":
        throw .NotFound(message: visualErrorWords().notFound)
      default:
        throw .TooLarge(message: visualErrorWords().tooLarge)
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

    // Deterministic non-retryable errors match core words and preserve classification.
    let expectedWords = visualErrorWords()
    for (id, expectedRetry, expectedMessage) in [
      ("visual-forbidden", false, expectedWords.forbidden),
      ("visual-behind", false, expectedWords.serverTooOld),
      ("visual-too-large", false, expectedWords.tooLarge),
      ("visual-missing", false, expectedWords.notFound),
    ] {
      do {
        _ = try await opened.visualStill(id)
        Issue.record("expected \(id) to throw")
      } catch {
        #expect(error.canRetry == expectedRetry, "unexpected canRetry for \(id)")
        #expect(error.message == expectedMessage, "expected core wording for \(id)")
      }
    }
    #expect(expectedWords.serverTooOld.contains("update Shaman there"))
    #expect(!expectedWords.serverTooOld.lowercased().contains("version"))
    #expect(!expectedWords.serverTooOld.lowercased().contains("floor"))
  }

  @Test("FakeConversation visuals scenario uses core cutting for placed visuals, inline links, and unresolved labels")
  func fakeConversationCoreCutting() {
    let items = FakeConversation.items(.visuals)
    #expect(
      items.contains { item in
        if case .visual(let preview, let message, _) = item.kind {
          return preview.visualId == FakeConversation.placedVisualID && message == "message:answer"
        }
        return false
      })
    #expect(
      items.contains { item in
        if case .agentBlock(_, _, _, let markdown, _, _) = item.kind {
          return markdown.contains("shaman-visual:\(FakeConversation.placedVisualID)")
        }
        return false
      },
      "inline shaman-visual link inside prose should stay clickable to exercise onOpenVisual")
    #expect(
      items.contains { item in
        if case .agentBlock(_, _, _, let markdown, _, _) = item.kind {
          return markdown.contains("Draft spike snapshot") && !markdown.contains("shaman-visual:visual-unresolved")
        }
        return false
      },
      "standalone unresolved visual link should degrade to plain label without URI")
  }

  @Test(
    "AgentBlockView resolves shaman-visual links strictly via Rust core and preserves origin across Conversation and Turn work"
  )
  func visualLinkTapAndOriginPreservation() async throws {
    var openedIDs: [String] = []
    var fallbackURLs: [URL] = []

    let cases: [(String, String?, Bool)] = [
      ("shaman-visual:visual-placed", "visual-placed", false),
      ("shaman-visual://visual-placed", "visual-placed", false),
      ("shaman-visual:visual-placed?x=1", nil, false),
      ("shaman-visual:visual-placed#frag", nil, false),
      ("shaman-visual://visual-placed/extra", nil, false),
      ("https://example.com/docs", nil, true),
    ]
    for (raw, expectedVisual, expectsFallback) in cases {
      let url = try #require(URL(string: raw))
      openedIDs.removeAll()
      fallbackURLs.removeAll()
      AgentBlockView.handleLink(
        url,
        onOpenVisual: { openedIDs.append($0) },
        fallback: { fallbackURLs.append($0) })
      #expect(openedIDs == (expectedVisual.map { [$0] } ?? []), "unexpected visual ID for \(raw)")
      #expect(fallbackURLs == (expectsFallback ? [url] : []), "unexpected fallback for \(raw)")
    }

    // Exercise SessionModel.openVisual from both Conversation and Turn work.
    let window = FakeCore(.visuals).window(kept: nil)
    let model = SessionModel(core: window, session: FakeConversation.visualSessionID)
    let followTask = Task { await model.follow() }
    defer {
      followTask.cancel()
      model.close()
    }

    let loadedRows = try await waitUntil {
      model.conversation.rows.contains {
        if case .visual(let preview, _, _) = $0.kind {
          return preview.visualId == FakeConversation.placedVisualID
        }
        return false
      }
    }
    #expect(loadedRows)

    let coordinator = VisualViewerCoordinator()
    model.openVisual(id: FakeConversation.placedVisualID, using: coordinator)
    #expect(coordinator.presented?.preview.visualId == FakeConversation.placedVisualID)
    #expect(coordinator.presented?.originID == "message:answer#visual:\(FakeConversation.placedVisualID)#0")

    coordinator.dismiss()
    let workItems = [
      WorkItem(id: "work-visual", kind: .visual(preview: FakeConversation.workVisualPreview))
    ]
    model.openVisual(id: FakeConversation.workVisualID, using: coordinator, workItems: workItems)
    #expect(coordinator.presented?.preview.visualId == FakeConversation.workVisualID)
    #expect(coordinator.presented?.originID == "work-visual")
  }

  @Test("SessionModel retries Forbidden stills when paused transitions to read-only even while withheld stays non-nil")
  func pausedToReadOnlyRetriesForbiddenStills() async throws {
    let png = makeSamplePNG()
    let readable = Atomic<Bool>(false)
    let scripted = ScriptedOpenedSession(
      reference: "workstation-key/paused-to-ro",
      fetchStill: { (_: String) async throws(VisualFetchError) in
        if !readable.load(ordering: .relaxed) {
          throw .Forbidden(message: visualErrorWords().forbidden)
        }
        return VisualPayload(mimeType: "image/png", bytes: png)
      })
    let window = FakeCore(.visuals).window(kept: nil)
    let model = SessionModel(core: window, route: SessionRoute(session: scripted.reference), opened: scripted)
    let followTask = Task { await model.follow() }
    defer {
      followTask.cancel()
      model.close()
    }

    scripted.emitFrame(
      makeScriptedFrame(
        composer: nil,
        withheld: "Access is paused",
        serverReachable: true,
        sessionsReadable: false))
    let sawPaused = try await waitUntil { model.frame?.sessionsReadable == false }
    #expect(sawPaused)

    model.visualStills.loadIfNeeded("v-1")
    let sawForbidden = try await waitUntil {
      if case .failed(.Forbidden) = model.visualStills.entry(for: "v-1") { return true }
      return false
    }
    #expect(sawForbidden)

    // Transition paused -> read-only: withheld remains non-nil, but sessionsReadable flips to true.
    readable.store(true, ordering: .relaxed)
    scripted.emitFrame(
      makeScriptedFrame(
        composer: nil,
        withheld: "Read-only access on workstation",
        serverReachable: true,
        sessionsReadable: true))

    let recovered = try await waitUntil {
      if case .loaded = model.visualStills.entry(for: "v-1") { return true }
      return false
    }
    #expect(recovered)
    #expect(model.frame?.withheld != nil)
  }

  @Test(
    "SessionModel retries Unreachable stills on disconnect and reconnect for subagent or read-only sessions without a composer"
  )
  func subagentDisconnectReconnectRetriesUnreachableStills() async throws {
    let png = makeSamplePNG()
    let reachable = Atomic<Bool>(false)
    let scripted = ScriptedOpenedSession(
      reference: "workstation-key/subagent-reconnect",
      fetchStill: { (_: String) async throws(VisualFetchError) in
        if !reachable.load(ordering: .relaxed) {
          throw .Unreachable(message: visualErrorWords().unreachable)
        }
        return VisualPayload(mimeType: "image/png", bytes: png)
      })
    let window = FakeCore(.visuals).window(kept: nil)
    let model = SessionModel(core: window, route: SessionRoute(session: scripted.reference), opened: scripted)
    let followTask = Task { await model.follow() }
    defer {
      followTask.cancel()
      model.close()
    }

    // Subagent frame has no composer and starts disconnected.
    scripted.emitFrame(
      makeScriptedFrame(
        composer: nil,
        withheld: nil,
        serverReachable: false,
        sessionsReadable: true))
    let sawDisconnected = try await waitUntil { model.frame?.serverReachable == false }
    #expect(sawDisconnected)
    #expect(model.frame?.composer == nil)

    model.visualStills.loadIfNeeded("v-sub")
    let sawUnreachable = try await waitUntil {
      if case .failed(.Unreachable) = model.visualStills.entry(for: "v-sub") { return true }
      return false
    }
    #expect(sawUnreachable)

    // Reconnect: still no composer, serverReachable flips to true.
    reachable.store(true, ordering: .relaxed)
    scripted.emitFrame(
      makeScriptedFrame(
        composer: nil,
        withheld: nil,
        serverReachable: true,
        sessionsReadable: true))

    let recovered = try await waitUntil {
      if case .loaded = model.visualStills.entry(for: "v-sub") { return true }
      return false
    }
    #expect(recovered)
  }

  @Test("SessionModel retries Forbidden stills when follow restarts after access returned while away")
  func restartingFollowAfterAccessReturnsRetriesForbiddenStills() async throws {
    let png = makeSamplePNG()
    let readable = Atomic<Bool>(false)
    let scripted = ScriptedOpenedSession(
      reference: "workstation-key/restart-follow",
      fetchStill: { (_: String) async throws(VisualFetchError) in
        if !readable.load(ordering: .relaxed) {
          throw .Forbidden(message: visualErrorWords().forbidden)
        }
        return VisualPayload(mimeType: "image/png", bytes: png)
      })
    let window = FakeCore(.visuals).window(kept: nil)
    let model = SessionModel(core: window, route: SessionRoute(session: scripted.reference), opened: scripted)
    defer { model.close() }

    let firstFollow = Task { await model.follow() }
    scripted.emitFrame(
      makeScriptedFrame(
        composer: nil,
        withheld: "Access is paused",
        serverReachable: true,
        sessionsReadable: false))
    let sawPaused = try await waitUntil { model.frame?.sessionsReadable == false }
    #expect(sawPaused)

    model.visualStills.loadIfNeeded("v-away")
    let sawForbidden = try await waitUntil {
      if case .failed(.Forbidden) = model.visualStills.entry(for: "v-away") { return true }
      return false
    }
    #expect(sawForbidden)

    // Stop following (as when navigating into Turn work), resume access while away, then follow again.
    firstFollow.cancel()
    await firstFollow.value

    readable.store(true, ordering: .relaxed)
    scripted.emitFrame(
      makeScriptedFrame(
        composer: nil,
        withheld: "Read-only access on workstation",
        serverReachable: true,
        sessionsReadable: true))

    let secondFollow = Task { await model.follow() }
    defer { secondFollow.cancel() }

    let recovered = try await waitUntil {
      if case .loaded = model.visualStills.entry(for: "v-away") { return true }
      return false
    }
    #expect(recovered)
  }
}

private func makeScriptedFrame(
  composer: Composer?,
  withheld: String?,
  serverReachable: Bool,
  sessionsReadable: Bool
) -> SessionFrame {
  SessionFrame(
    title: "Scripted",
    place: "workstation",
    tags: [],
    gone: nil,
    bar: nil,
    composer: composer,
    withheld: withheld,
    queued: [],
    intervention: nil,
    tree: nil,
    watchControls: nil,
    waiting: [],
    steppedBack: false,
    serverReachable: serverReachable,
    sessionsReadable: sessionsReadable)
}

private final class ScriptedOpenedSession: OpenedSession {
  let reference: String
  private let fetchStill: @Sendable (String) async throws(VisualFetchError) -> VisualPayload
  private let frameContinuations = Mutex<[UUID: AsyncStream<SessionFrame>.Continuation]>([:])
  private let latestFrame = Mutex<SessionFrame?>(nil)

  init(
    reference: String,
    fetchStill: @escaping @Sendable (String) async throws(VisualFetchError) -> VisualPayload
  ) {
    self.reference = reference
    self.fetchStill = fetchStill
  }

  func emitFrame(_ frame: SessionFrame) {
    latestFrame.withLock { $0 = frame }
    let continuations = frameContinuations.withLock { Array($0.values) }
    for continuation in continuations {
      continuation.yield(frame)
    }
  }

  func tryAgain() async throws(ActError) {}

  func frame() -> AsyncStream<SessionFrame> {
    let id = UUID()
    return AsyncStream(bufferingPolicy: .unbounded) { continuation in
      if let current = latestFrame.withLock({ $0 }) {
        continuation.yield(current)
      }
      frameContinuations.withLock { $0[id] = continuation }
      continuation.onTermination = { [weak self] _ in
        _ = self?.frameContinuations.withLock { $0.removeValue(forKey: id) }
      }
    }
  }

  func conversation() -> AsyncStream<ConversationChange> {
    AsyncStream { $0.yield(.whole(items: [])) }
  }

  func work(_ turn: String?) -> AsyncStream<TurnWork> {
    AsyncStream { $0.yield(TurnWork(title: "", items: [], empty: nil)) }
  }

  func detail(_ activity: String) -> AsyncStream<ActivityDetail> {
    AsyncStream { $0.yield(ActivityDetail(title: "", facts: [], sections: [])) }
  }

  func tree() -> AsyncStream<SubagentTree> {
    AsyncStream { $0.yield(SubagentTree(title: "Subagents", count: nil, loading: nil, failed: nil, rows: [])) }
  }

  func updateWatches(_ action: WatchAction) async throws(ActError) {}
  func dismissWatches() {}
  func stopSubagent(_ session: String) async throws(ActError) {}

  func close() {
    let continuations = frameContinuations.withLock { map -> [AsyncStream<SessionFrame>.Continuation] in
      let all = Array(map.values)
      map.removeAll()
      return all
    }
    for continuation in continuations {
      continuation.finish()
    }
  }

  func send(_ text: String) async throws(ActError) {}
  func queue(_ text: String) async throws(ActError) {}
  func steerNow(_ prompt: String) async throws(ActError) {}
  func cancelQueued(_ prompt: String) async throws(ActError) {}
  func lowerPosture() async throws(ActError) {}
  func stop() async throws(ActError) {}
  func decide(_ approval: String, _ decision: DecisionKind) async throws(ActError) {}
  func answer(_ questionnaire: String, _ answers: [GivenAnswer]) async throws(ActError) {}
  func decline(_ questionnaire: String) async throws(ActError) {}
  func dismiss() {}
  func review() {}
  func messageMarkdown(_ message: String) -> String? { nil }

  func visualSummary(_ visualID: String) async throws(VisualFetchError) -> VisualSummary {
    throw .NotFound(message: visualErrorWords().notFound)
  }

  func visualStill(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
    try await fetchStill(visualID)
  }

  func visualDocumentBundle(_ visualID: String) async throws(VisualFetchError) -> VisualDocumentBundle {
    throw .NotFound(message: visualErrorWords().notFound)
  }

  func visualExport(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
    throw .NotFound(message: visualErrorWords().notFound)
  }
}
