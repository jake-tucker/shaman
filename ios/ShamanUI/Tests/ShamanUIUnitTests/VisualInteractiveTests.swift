import Foundation
import ShamanCore
import Synchronization
import Testing
import UIKit

@testable import ShamanUI

private func sampleBundle(id: String = "v1") -> VisualDocumentBundle {
  VisualDocumentBundle(
    html: Data("<!doctype html><html><body><p>Hello \(id)</p></body></html>".utf8),
    assets: [
      VisualCapturedAsset(
        key: "assets/chart.js",
        contentHash: "h-chart-\(id)",
        mimeType: "application/javascript",
        bytes: Data("window.ok=1;".utf8)),
      VisualCapturedAsset(
        key: "assets/icon.png",
        contentHash: "h-icon-\(id)",
        mimeType: "image/png",
        bytes: Data([0x89, 0x50, 0x4E, 0x47])),
    ])
}

@MainActor
private func waitForCondition(
  timeout: Duration = .seconds(3),
  _ predicate: () -> Bool
) async throws -> Bool {
  let deadline = ContinuousClock.now + timeout
  while ContinuousClock.now < deadline {
    if predicate() { return true }
    try await Task.sleep(for: .milliseconds(15))
  }
  return predicate()
}

@Suite("Visual isolation policy, theme CSS, and live store")
struct VisualInteractiveTests {
  @Test("normalizeAssetPath allows safe relative paths and rejects traversal or schemes")
  func normalizeAssetPaths() {
    #expect(VisualIsolationPolicy.normalizeAssetPath("assets/chart.js") == "assets/chart.js")
    #expect(VisualIsolationPolicy.normalizeAssetPath("/lib/katex/katex.min.css") == "lib/katex/katex.min.css")
    #expect(VisualIsolationPolicy.normalizeAssetPath("") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath(".") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("..") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("../secret.txt") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("assets/../secret.txt") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("assets//double.js") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("assets\\win.js") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("https://example.com/a.js") == nil)
    #expect(VisualIsolationPolicy.normalizeAssetPath("assets/bad\0null.js") == nil)
  }

  @Test("allowNavigation permits only top-level in-memory index.html and fragments")
  func navigationPolicyAllowsOnlyDocumentOrigin() {
    #expect(VisualIsolationPolicy.allowNavigation(url: VisualIsolationPolicy.documentURL, isMainFrame: true))
    #expect(
      VisualIsolationPolicy.allowNavigation(
        url: URL(string: "shaman-visual-doc://visual.invalid/index.html#section-2"),
        isMainFrame: true))
    #expect(!VisualIsolationPolicy.allowNavigation(url: VisualIsolationPolicy.documentURL, isMainFrame: false))
    #expect(
      !VisualIsolationPolicy.allowNavigation(
        url: URL(string: "shaman-visual-doc://visual.invalid/assets/chart.js"),
        isMainFrame: true))
    #expect(!VisualIsolationPolicy.allowNavigation(url: URL(string: "https://example.com/"), isMainFrame: true))
    #expect(!VisualIsolationPolicy.allowNavigation(url: URL(string: "file:///etc/passwd"), isMainFrame: true))
    #expect(!VisualIsolationPolicy.allowNavigation(url: URL(string: "about:blank"), isMainFrame: true))
    #expect(!VisualIsolationPolicy.allowNavigation(url: nil, isMainFrame: true))
  }

  @Test("VisualResourceResolver serves immutable HTML with sandbox CSP and captured assets only")
  func resourceResolverEnforcesSandboxHeadersAndBundleBoundary() {
    let resolver = VisualResourceResolver(bundle: sampleBundle())

    let doc = resolver.resolve(VisualIsolationPolicy.documentURL)
    guard case .serve(let status, let mime, let bytes, let headers) = doc else {
      Issue.record("expected index.html to be served")
      return
    }
    #expect(status == 200)
    #expect(mime == "text/html; charset=utf-8")
    #expect(String(data: bytes, encoding: .utf8)?.contains("Hello v1") == true)
    let csp = headers["Content-Security-Policy"] ?? ""
    #expect(csp.contains("sandbox allow-scripts"))
    #expect(!csp.contains("allow-same-origin"))
    #expect(csp.contains("default-src 'none'"))
    #expect(csp.contains("connect-src 'none'"))
    #expect(headers["X-Content-Type-Options"] == "nosniff")
    #expect(headers["Referrer-Policy"] == "no-referrer")
    #expect(headers["Cache-Control"] == "no-store")

    let asset = resolver.resolve("shaman-visual-doc://visual.invalid/assets/chart.js?v=1")
    guard case .serve(let assetStatus, let assetMime, _, let assetHeaders) = asset else {
      Issue.record("expected captured asset to be served")
      return
    }
    #expect(assetStatus == 200)
    #expect(assetMime == "application/javascript")
    #expect(assetHeaders["Access-Control-Allow-Origin"] == "*")
    #expect(assetHeaders["X-Content-Type-Options"] == "nosniff")

    #expect(resolver.resolve("shaman-visual-doc://visual.invalid/assets/missing.js") == .block)
    #expect(resolver.resolve("shaman-visual-doc://visual.invalid/../etc/passwd") == .block)
    #expect(resolver.resolve("https://example.com/assets/chart.js") == .block)
  }

  @Test("contentRuleListJSON is valid allowlist JSON blocking everything outside visual scheme, data, and blob")
  func contentRuleListIsValidAllowlistJSON() throws {
    let data = Data(VisualIsolationPolicy.contentRuleListJSON.utf8)
    let rules = try #require(try JSONSerialization.jsonObject(with: data) as? [[String: Any]])
    #expect(rules.count == 4)
    let firstAction = (rules[0]["action"] as? [String: String])?["type"]
    let firstFilter = (rules[0]["trigger"] as? [String: String])?["url-filter"]
    #expect(firstAction == "block")
    #expect(firstFilter == ".*")
  }

  @Test("VisualThemeCSS populates all 64 documented variables for light and dark without forcing color-scheme")
  func themeCSSPopulatesDocumentedVariablesWithoutForcingColorScheme() {
    let light = VisualThemeCSS(traitCollection: UITraitCollection(userInterfaceStyle: .light))
    let dark = VisualThemeCSS(traitCollection: UITraitCollection(userInterfaceStyle: .dark))

    #expect(light.appearance == .light)
    #expect(dark.appearance == .dark)
    #expect(light.variables.count == VisualThemeCSS.documentedVariables.count)
    #expect(dark.variables.count == VisualThemeCSS.documentedVariables.count)

    for name in VisualThemeCSS.documentedVariables {
      #expect(light.value(for: name) != nil, "missing light variable \(name)")
      #expect(dark.value(for: name) != nil, "missing dark variable \(name)")
    }

    #expect(light.value(for: "--shaman-appearance") == "light")
    #expect(dark.value(for: "--shaman-appearance") == "dark")
    #expect(light.value(for: "--shaman-bg") != dark.value(for: "--shaman-bg"))
    #expect(light.value(for: "--shaman-fg") != dark.value(for: "--shaman-fg"))

    let css = dark.stylesheet()
    #expect(!css.contains("color-scheme"))
    #expect(!css.contains("body {"))
    #expect(dark.bootstrapScript().contains("shaman-theme-change"))
    #expect(dark.bootstrapScript().contains("Object.freeze"))
    #expect(dark.liveUpdateScript().contains("__shamanApplyTheme"))
  }

  @Test("VisualLiveStore enforces 3-slot per-window LRU offscreen eviction and refreshes recency on re-show")
  @MainActor
  func lruEvictsOldestOffscreenAfterThreeSlots() async throws {
    let liveStore = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    liveStore.registerSession("s1") { id in sampleBundle(id: id) }

    let keys = (1...5).map { VisualInstanceKey(sessionKey: "s1", originID: "o\($0)", visualID: "v\($0)") }
    for key in keys.prefix(4) {
      liveStore.markInlineVisible(key)
    }
    #expect(try await waitForCondition { liveStore.liveHostCount == 4 })

    // Hide v1, v2, v3, v4 in order -> v1 must be evicted when v4 pushes offscreen count past 3.
    for key in keys.prefix(4) {
      liveStore.markInlineHidden(key)
    }
    #expect(liveStore.retainedOffscreenCount == 3)
    #expect(liveStore.offscreenKeys == [keys[1], keys[2], keys[3]])
    #expect(liveStore.host(for: keys[0]) == nil)
    #expect(liveStore.host(for: keys[1]) != nil)

    // Re-showing and hiding v2 moves it to MRU, so hiding v5 evicts v3 instead of v2.
    liveStore.markInlineVisible(keys[1])
    liveStore.markInlineHidden(keys[1])
    liveStore.markInlineVisible(keys[4])
    #expect(try await waitForCondition { liveStore.host(for: keys[4]) != nil })
    liveStore.markInlineHidden(keys[4])

    #expect(liveStore.retainedOffscreenCount == 3)
    #expect(liveStore.offscreenKeys == [keys[3], keys[1], keys[4]])
    #expect(liveStore.host(for: keys[2]) == nil)
    #expect(liveStore.host(for: keys[1]) != nil)

    liveStore.releaseSession("s1")
    #expect(liveStore.liveHostCount == 0)
  }

  @Test("VisualLiveStore keeps expanded visual visible while inline hides and releases offscreen on memory warning")
  @MainActor
  func expandedSurvivesInlineHideAndMemoryWarningEvictsOffscreen() async throws {
    let store = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    store.registerSession("s1") { id in sampleBundle(id: id) }

    let expanded = VisualInstanceKey(sessionKey: "s1", originID: "o-exp", visualID: "v-exp")
    let off1 = VisualInstanceKey(sessionKey: "s1", originID: "o-1", visualID: "v-1")
    let off2 = VisualInstanceKey(sessionKey: "s1", originID: "o-2", visualID: "v-2")

    store.markInlineVisible(expanded)
    store.markInlineVisible(off1)
    store.markInlineVisible(off2)
    #expect(
      try await waitForCondition {
        store.host(for: expanded) != nil && store.host(for: off1) != nil && store.host(for: off2) != nil
      })

    let originalHost = store.host(for: expanded)
    #expect(originalHost != nil)

    // Expanding keeps the visual visible even when its inline cell unmounts.
    store.markExpanded(expanded)
    store.markInlineHidden(expanded)
    store.markInlineHidden(off1)
    store.markInlineHidden(off2)

    #expect(store.retainedOffscreenCount == 2)
    #expect(store.host(for: expanded) === originalHost)

    // Memory warning tears down all offscreen hosts while preserving the actively expanded one.
    store.handleMemoryWarning()
    #expect(store.retainedOffscreenCount == 0)
    #expect(store.host(for: off1) == nil)
    #expect(store.host(for: off2) == nil)
    #expect(store.host(for: expanded) === originalHost)

    store.releaseSession("s1")
  }

  @Test("VisualLiveStore parks up to 3 offscreen live visuals across session changes and releases gone sessions")
  @MainActor
  func parkSessionRetainsUpToThreeAcrossSessions() async throws {
    let store = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    for session in ["s1", "s2", "s3", "s4"] {
      store.registerSession(session) { id in sampleBundle(id: id) }
    }

    let k1 = VisualInstanceKey(sessionKey: "s1", originID: "o1", visualID: "v1")
    let k2 = VisualInstanceKey(sessionKey: "s2", originID: "o2", visualID: "v2")
    let k3 = VisualInstanceKey(sessionKey: "s3", originID: "o3", visualID: "v3")
    let k4 = VisualInstanceKey(sessionKey: "s4", originID: "o4", visualID: "v4")

    // Visit s1 -> park s1 -> host stays warm in offscreen LRU.
    store.markInlineVisible(k1)
    #expect(try await waitForCondition { store.host(for: k1) != nil })
    let host1 = store.host(for: k1)
    store.parkSession("s1")
    #expect(store.retainedOffscreenCount == 1)
    #expect(store.host(for: k1) === host1)

    // Reopening s1 reuses the exact same live host instance without refiring a fresh mount.
    store.registerSession("s1") { id in sampleBundle(id: id) }
    store.markInlineVisible(k1)
    #expect(store.host(for: k1) === host1)
    #expect(store.retainedOffscreenCount == 0)

    // Park s1, s2, s3, then s4: only the oldest (s1) is evicted, retaining 3 across sessions.
    store.parkSession("s1")
    for (session, key) in [("s2", k2), ("s3", k3), ("s4", k4)] {
      store.markInlineVisible(key)
      #expect(try await waitForCondition { store.host(for: key) != nil })
      store.parkSession(session)
    }

    #expect(store.retainedOffscreenCount == 3)
    #expect(store.offscreenKeys == [k2, k3, k4])
    #expect(store.host(for: k1) == nil)
    #expect(store.host(for: k2) != nil)
    #expect(store.host(for: k3) != nil)
    #expect(store.host(for: k4) != nil)

    // Deleting / releasing a gone session tears down its parked host immediately.
    store.releaseSession("s3")
    #expect(store.host(for: k3) == nil)
    #expect(store.offscreenKeys == [k2, k4])
  }

  @Test("VisualLiveStore honors Interactive, OnDemand, and Static display modes and deduplicates bundle fetches")
  @MainActor
  func displayModesAndFetchDeduplication() async throws {
    let fetchCount = Atomic<Int>(0)
    let (gate, releaseGate) = AsyncStream<Void>.makeStream()
    let store = VisualLiveStore(displayMode: .onDemand, maxRetainedOffscreen: 3)
    store.registerSession("s1") { id in
      _ = fetchCount.add(1, ordering: .relaxed)
      for await _ in gate { break }
      return sampleBundle(id: id)
    }

    let k1 = VisualInstanceKey(sessionKey: "s1", originID: "o1", visualID: "shared")
    let k2 = VisualInstanceKey(sessionKey: "s1", originID: "o2", visualID: "shared")

    // On-demand does not fetch or mount until activated.
    store.markInlineVisible(k1)
    store.markInlineVisible(k2)
    await Task.yield()
    #expect(store.needsOnDemandActivation(for: k1))
    #expect(fetchCount.load(ordering: .relaxed) == 0)
    #expect(store.liveHostCount == 0)

    // Switching to interactive fetches once for both placements sharing the same visualID.
    store.setDisplayMode(.interactive)
    #expect(try await waitForCondition { fetchCount.load(ordering: .relaxed) == 1 })
    releaseGate.yield()
    releaseGate.finish()
    #expect(try await waitForCondition { store.liveHostCount == 2 })
    #expect(fetchCount.load(ordering: .relaxed) == 1)

    // Switching to static tears down all live instances immediately and refuses activation.
    store.setDisplayMode(.static)
    #expect(store.liveHostCount == 0)
    store.activateInteractive(k1)
    #expect(store.liveHostCount == 0)
    #expect(!store.showsInteractive(for: k1))
  }

  @Test("VisualLiveStore fails closed on bundle fetch error without mounting a web view")
  @MainActor
  func bundleFetchFailureFailsClosed() async throws {
    let store = VisualLiveStore(displayMode: .interactive, maxRetainedOffscreen: 3)
    store.registerSession("s1") { (_: String) async throws(VisualFetchError) in
      throw .Forbidden(message: visualErrorWords().forbidden)
    }

    let key = VisualInstanceKey(sessionKey: "s1", originID: "o1", visualID: "v-denied")
    store.markInlineVisible(key)
    #expect(try await waitForCondition { store.stage(for: key) == .failed(visualErrorWords().forbidden) })

    #expect(store.host(for: key) == nil)
    #expect(store.stage(for: key) == .failed(visualErrorWords().forbidden))
  }

  @Test("FakeCore setVisualDisplay updates ThisDevice.visualDisplay live for observers")
  func fakeCoreVisualDisplayStreamUpdates() async throws {
    let core = FakeCore(.visuals)
    let (subscribed, markSubscribed) = AsyncStream<Void>.makeStream()
    let task = Task<[VisualDisplay], Never> {
      var seen: [VisualDisplay] = []
      for await device in core.thisDevice() {
        seen.append(device.visualDisplay.selected)
        if seen.count == 1 {
          markSubscribed.yield()
          markSubscribed.finish()
        }
        if seen.count == 3 { break }
      }
      return seen
    }
    defer { task.cancel() }

    // Wait deterministically for the initial emission before writing updates.
    for await _ in subscribed { break }
    try await core.setVisualDisplay(.onDemand)
    try await core.setVisualDisplay(.static)

    let seen = try await withThrowingTaskGroup(of: [VisualDisplay].self) { group in
      group.addTask { await task.value }
      group.addTask {
        try await Task.sleep(for: .seconds(5))
        throw CancellationError()
      }
      let result = try await group.next() ?? []
      group.cancelAll()
      return result
    }

    #expect(seen == [.interactive, .onDemand, .static])
  }
}
