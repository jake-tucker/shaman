import Foundation
import ShamanCore
import SwiftUI
import UIKit

/// Stable identity for one placed interactive visual instance inside a window.
public struct VisualInstanceKey: Hashable, Sendable {
  public let sessionKey: String
  public let originID: String
  public let visualID: String

  public init(sessionKey: String, originID: String, visualID: String) {
    self.sessionKey = sessionKey
    self.originID = originID
    self.visualID = visualID
  }
}

/// Window-scoped lifecycle manager for interactive HTML visuals on iOS (`#1233`, `#1211`).
///
/// Enforces:
/// - Core-driven display mode (`Interactive` / `OnDemand` / `Static`), reacting immediately to live changes.
/// - Same-instance `IsolatedVisualHost` reuse across inline presentation and full-screen expansion.
/// - Bounded per-window offscreen live retention (`maxRetainedOffscreen = 3` LRU eviction back to still).
/// - Immediate offscreen teardown under iOS memory pressure (`UIApplication.didReceiveMemoryWarningNotification`).
/// - Local, transient interaction state (never serialized or persisted to iOS preferences or the Server).
/// - Fail-closed fallback to still preview + text description when document fetch, rule compilation, or web content
///   process fails.
@MainActor @Observable
public final class VisualLiveStore {
  public enum Stage: Equatable {
    case idle
    case loadingDocument
    case mounting
    case ready
    case failed(String)
  }

  public typealias BundleFetcher = @Sendable (String) async throws(VisualFetchError) -> VisualDocumentBundle

  /// Maximum number of offscreen live `WKWebView` instances kept warm per window before LRU eviction back to still.
  public let maxRetainedOffscreen: Int
  /// Current window display mode sourced from `DeviceCore.thisDevice().visualDisplay.selected`.
  public private(set) var displayMode: VisualDisplay

  /// Observable per-instance live stage.
  private var stages: [VisualInstanceKey: Stage] = [:]
  /// Per-card transient override: user explicitly tapped "Show still" while in interactive or on-demand mode.
  private var userPrefersStill: Set<VisualInstanceKey> = []
  /// Per-card transient activation: user explicitly tapped "Load interactive" in on-demand mode.
  private var userActivated: Set<VisualInstanceKey> = []
  /// Per-card transient inline touch-scroll lock: user explicitly opted into panning/scrolling inside an inline visual.
  private var inlineScrollActive: Set<VisualInstanceKey> = []
  /// Observable counter bumped whenever any mounted host's live-snapshot capture readiness changes.
  private var captureReadinessGeneration: UInt64 = 0

  /// Live isolated hosts keyed by placement.
  @ObservationIgnored private var hosts: [VisualInstanceKey: IsolatedVisualHost] = [:]
  /// Currently visible inline placements keyed to the active card token(s) so an outgoing view's delayed `onDisappear`
  /// during a navigation transition cannot clobber a newly appeared card for the same session/placement.
  @ObservationIgnored private var inlineTokens: [VisualInstanceKey: Set<UUID>] = [:]
  @ObservationIgnored private static let defaultInlineToken = UUID(uuidString: "00000000-0000-0000-0000-000000000000")!
  /// Currently expanded placement in `VisualViewerScreen` (kept visible even if the inline cell scrolls offscreen).
  /// Observed so `VisualPreviewCard` waits until the modal finishes disappearing before re-attaching the `WKWebView`.
  public private(set) var expandedKey: VisualInstanceKey?
  /// Offscreen live instances ordered oldest-first (LRU at index 0, MRU at end).
  @ObservationIgnored private var offscreenLRU: [VisualInstanceKey] = []

  /// Bounded cache of immutable fetched document bundles keyed by `(sessionKey, visualID)`.
  @ObservationIgnored private var bundles: [BundleCacheKey: VisualDocumentBundle] = [:]
  @ObservationIgnored private var bundleOrder: [BundleCacheKey] = []
  @ObservationIgnored private let maxCachedBundles = 12
  /// In-flight bundle fetch tasks deduplicated per `(sessionKey, visualID)`.
  @ObservationIgnored private var inFlightFetches: [BundleCacheKey: Task<Void, Never>] = [:]
  /// Keys waiting on a currently running bundle fetch.
  @ObservationIgnored private var waitingKeys: [BundleCacheKey: Set<VisualInstanceKey>] = [:]
  /// Registered session bundle fetchers keyed by `sessionKey`.
  @ObservationIgnored private var fetchers: [String: BundleFetcher] = [:]
  /// Injectable rule compiler for deterministic isolation-failure testing.
  @ObservationIgnored private let ruleCompiler: IsolatedVisualHost.ContentRuleCompiler?
  /// NotificationCenter token for `UIApplication.didReceiveMemoryWarningNotification`.
  @ObservationIgnored private var memoryWarningObserver: (any NSObjectProtocol)?

  private struct BundleCacheKey: Hashable {
    let sessionKey: String
    let visualID: String
  }

  public init(
    displayMode: VisualDisplay = .interactive,
    maxRetainedOffscreen: Int = 3,
    ruleCompiler: IsolatedVisualHost.ContentRuleCompiler? = nil
  ) {
    self.displayMode = displayMode
    self.maxRetainedOffscreen = max(0, maxRetainedOffscreen)
    self.ruleCompiler = ruleCompiler
    self.memoryWarningObserver = NotificationCenter.default.addObserver(
      forName: UIApplication.didReceiveMemoryWarningNotification,
      object: nil,
      queue: .main
    ) { [weak self] _ in
      MainActor.assumeIsolated {
        self?.handleMemoryWarning()
      }
    }
  }

  isolated deinit {
    if let observer = memoryWarningObserver {
      NotificationCenter.default.removeObserver(observer)
    }
  }

  // MARK: - Display Mode & Registration

  /// Updates the window's active display mode from `ThisDevice.visualDisplay.selected`.
  public func setDisplayMode(_ mode: VisualDisplay) {
    guard mode != displayMode else { return }
    displayMode = mode
    switch mode {
    case .static:
      // Static mode runs zero page scripts: tear down every live instance immediately.
      userActivated.removeAll()
      userPrefersStill.removeAll()
      inlineScrollActive.removeAll()
      teardownAllHosts()
    case .onDemand:
      // Keep only explicitly visible instances that the user already activated or is currently interacting with;
      // unactivated inline instances revert to still cleanly.
      let keysToTearDown = Array(hosts.keys).filter { !userActivated.contains($0) && expandedKey != $0 }
      for key in keysToTearDown {
        evictHost(for: key)
      }
    case .interactive:
      // Mount any currently visible placements that aren't explicitly set to "Show still".
      for key in allVisibleKeys() where shouldMount(key) {
        ensureMounted(key)
      }
    }
  }

  /// Registers the authorized Pairing document-bundle fetcher for one open Session.
  public func registerSession(_ sessionKey: String, fetcher: @escaping BundleFetcher) {
    fetchers[sessionKey] = fetcher
  }

  /// Parks a navigated-away Session without destroying its warm live visuals: removes the closed bundle fetcher and
  /// cancels in-flight fetches, marks placements hidden, and moves live hosts into the window-scoped 3-slot offscreen
  /// LRU so returning to a recent Session preserves live JS state across session changes.
  public func parkSession(_ sessionKey: String) {
    fetchers.removeValue(forKey: sessionKey)
    for (cacheKey, task) in inFlightFetches where cacheKey.sessionKey == sessionKey {
      task.cancel()
      inFlightFetches.removeValue(forKey: cacheKey)
      if let keys = waitingKeys.removeValue(forKey: cacheKey) {
        for key in keys where stages[key] == .loadingDocument {
          stages[key] = .idle
        }
      }
    }
    if expandedKey?.sessionKey == sessionKey {
      expandedKey = nil
    }
    let sessionKeys = Set(hosts.keys).union(inlineTokens.keys).filter { $0.sessionKey == sessionKey }
    for key in sessionKeys {
      inlineTokens.removeValue(forKey: key)
      inlineScrollActive.remove(key)
      if let host = hosts[key] {
        host.setScrollInteractive(false)
        if case .failed = stages[key] {
          evictHost(for: key)
        } else {
          moveToOffscreenLRU(key)
        }
      }
    }
  }

  /// Tears down all live instances, cancels in-flight fetches, and drops cached bundles for a deleted or gone Session.
  public func releaseSession(_ sessionKey: String) {
    fetchers.removeValue(forKey: sessionKey)
    for (cacheKey, task) in inFlightFetches where cacheKey.sessionKey == sessionKey {
      task.cancel()
      inFlightFetches.removeValue(forKey: cacheKey)
      waitingKeys.removeValue(forKey: cacheKey)
    }
    bundles = bundles.filter { $0.key.sessionKey != sessionKey }
    bundleOrder.removeAll { $0.sessionKey == sessionKey }

    let matchingKeys = Set(hosts.keys).union(stages.keys).union(inlineTokens.keys).filter {
      $0.sessionKey == sessionKey
    }
    for key in matchingKeys {
      evictHost(for: key)
      inlineTokens.removeValue(forKey: key)
      if expandedKey == key {
        expandedKey = nil
      }
      userActivated.remove(key)
      userPrefersStill.remove(key)
      inlineScrollActive.remove(key)
    }
  }

  // MARK: - Queries

  /// Current live stage for `key`.
  public func stage(for key: VisualInstanceKey) -> Stage {
    stages[key] ?? .idle
  }

  /// Existing live `IsolatedVisualHost` for `key`, if currently mounted.
  public func host(for key: VisualInstanceKey) -> IsolatedVisualHost? {
    hosts[key]
  }

  /// Whether this placement should currently present the interactive host rather than the still preview.
  public func showsInteractive(for key: VisualInstanceKey) -> Bool {
    guard displayMode != .static else { return false }
    if userPrefersStill.contains(key) { return false }
    switch displayMode {
    case .interactive:
      return true
    case .onDemand:
      return userActivated.contains(key)
    case .static:
      return false
    }
  }

  /// Whether this placement is showing still because of `.onDemand` (and therefore offers "Load interactive").
  public func needsOnDemandActivation(for key: VisualInstanceKey) -> Bool {
    displayMode == .onDemand && !userActivated.contains(key) && !userPrefersStill.contains(key)
  }

  /// Whether the user explicitly switched this placement to still while interactive display is otherwise available.
  public func isShowingStillByChoice(for key: VisualInstanceKey) -> Bool {
    displayMode != .static && userPrefersStill.contains(key)
  }

  /// Whether `key` is currently owned by the full-screen `VisualViewerScreen`.
  public func isExpanded(_ key: VisualInstanceKey) -> Bool {
    expandedKey == key
  }

  /// Whether inline touch dragging/scrolling is currently enabled for `key`.
  public func isInlineScrollInteractive(for key: VisualInstanceKey) -> Bool {
    inlineScrollActive.contains(key)
  }

  /// Whether a native live viewport PNG snapshot can reliably be captured for `key` in this presentation.
  ///
  /// Returns `true` only when the visual is live, `.ready`, owned by this presentation (`expanded` vs inline), and
  /// visibly mounted in a window with non-zero bounds. Never returns `true` for stills, loading, failed, `.static`,
  /// unactivated `.onDemand`, or offscreen visuals.
  public func canCaptureLiveSnapshot(for key: VisualInstanceKey, expanded: Bool) -> Bool {
    _ = captureReadinessGeneration
    guard showsInteractive(for: key), stage(for: key) == .ready else { return false }
    if expanded {
      guard expandedKey == key else { return false }
    } else {
      guard expandedKey != key, !(inlineTokens[key]?.isEmpty ?? true) else { return false }
    }
    return hosts[key]?.isCaptureReady == true
  }

  /// Captures a PNG snapshot of the current live `WKWebView` viewport for `key` without reloading or substituting a
  /// stored still. Returns `nil` when capture is unavailable or fails.
  public func captureLivePNG(for key: VisualInstanceKey, expanded: Bool) async -> Data? {
    guard canCaptureLiveSnapshot(for: key, expanded: expanded), let host = hosts[key] else {
      return nil
    }
    return try? await host.captureLivePNG()
  }

  #if DEBUG
    /// Number of currently live `IsolatedVisualHost` instances in this window (exposed for debug unit & hosted tests).
    public var liveHostCount: Int {
      hosts.count
    }

    /// Number of currently retained offscreen `IsolatedVisualHost` instances (exposed for debug unit & hosted tests).
    public var retainedOffscreenCount: Int {
      offscreenLRU.count
    }

    /// Ordered offscreen LRU keys (oldest first, exposed for debug unit & hosted tests).
    public var offscreenKeys: [VisualInstanceKey] {
      offscreenLRU
    }
  #endif

  // MARK: - Visibility & Same-Instance Reparenting Lifecycle

  /// Called when an inline card appears on screen.
  public func markInlineVisible(_ key: VisualInstanceKey, token: UUID? = nil) {
    inlineTokens[key, default: []].insert(token ?? Self.defaultInlineToken)
    captureReadinessGeneration &+= 1
    offscreenLRU.removeAll { $0 == key }
    if shouldMount(key) {
      ensureMounted(key)
    }
  }

  /// Called when an inline card scrolls off screen or unmounts.
  ///
  /// If `key` is currently expanded in `VisualViewerScreen` or still owned by a newer inline card token, it remains
  /// visible and is NOT moved to offscreen LRU.
  public func markInlineHidden(_ key: VisualInstanceKey, token: UUID? = nil) {
    if let token {
      guard var tokens = inlineTokens[key], tokens.remove(token) != nil else { return }
      if tokens.isEmpty {
        inlineTokens.removeValue(forKey: key)
      } else {
        inlineTokens[key] = tokens
      }
    } else {
      inlineTokens.removeValue(forKey: key)
    }
    captureReadinessGeneration &+= 1
    if !isVisible(key) {
      inlineScrollActive.remove(key)
      if hosts[key] != nil {
        moveToOffscreenLRU(key)
      }
    }
  }

  /// Called when `VisualViewerScreen` opens for `key`.
  public func markExpanded(_ key: VisualInstanceKey) {
    if let previous = expandedKey, previous != key {
      expandedKey = nil
      if !isVisible(previous), hosts[previous] != nil {
        moveToOffscreenLRU(previous)
      }
    }
    expandedKey = key
    offscreenLRU.removeAll { $0 == key }
    if shouldMount(key) {
      ensureMounted(key)
    }
  }

  /// Called when `VisualViewerScreen` closes for `key`.
  public func markCollapsed(_ key: VisualInstanceKey) {
    guard expandedKey == key else { return }
    expandedKey = nil
    if !isVisible(key), hosts[key] != nil {
      moveToOffscreenLRU(key)
    }
  }

  // MARK: - User Actions

  /// Explicitly loads or returns to the live interactive view ("Load interactive" / "Show interactive").
  public func activateInteractive(_ key: VisualInstanceKey, traitCollection: UITraitCollection = .current) {
    guard displayMode != .static else { return }
    userPrefersStill.remove(key)
    userActivated.insert(key)
    offscreenLRU.removeAll { $0 == key }
    ensureMounted(key, traitCollection: traitCollection)
  }

  /// Switches this placement to the still preview ("Show still") while keeping interactive display toggleable back on.
  public func showStill(_ key: VisualInstanceKey) {
    userPrefersStill.insert(key)
    inlineScrollActive.remove(key)
    if hosts[key] != nil {
      moveToOffscreenLRU(key)
    }
  }

  /// Toggles inline touch-scrolling inside `key` so vertical transcript swipes stay responsive by default.
  public func setInlineScrollInteractive(_ enabled: Bool, for key: VisualInstanceKey) {
    if enabled {
      inlineScrollActive.insert(key)
    } else {
      inlineScrollActive.remove(key)
    }
    hosts[key]?.setScrollInteractive(enabled)
  }

  /// Restarts the live interactive visual from its immutable published bundle, resetting JS state and recovering from
  /// failures or web-content termination.
  public func restart(_ key: VisualInstanceKey, traitCollection: UITraitCollection = .current) {
    guard displayMode != .static else { return }
    userPrefersStill.remove(key)
    if displayMode == .onDemand {
      userActivated.insert(key)
    }
    offscreenLRU.removeAll { $0 == key }
    if let host = hosts[key] {
      stages[key] = .mounting
      host.restart(traitCollection: traitCollection)
    } else {
      // Clear any previous failure stage and remount fresh (using cached immutable bundle if present, or refetching).
      stages[key] = .idle
      ensureMounted(key, traitCollection: traitCollection)
    }
  }

  /// Retries failed interactive loads for `sessionKey` once connectivity or session readability is restored.
  public func retryFailures(forSession sessionKey: String) {
    let failedKeys = stages.compactMap { key, stage -> VisualInstanceKey? in
      guard key.sessionKey == sessionKey, case .failed = stage else { return nil }
      return key
    }
    for key in failedKeys {
      stages[key] = .idle
      if isVisible(key), shouldMount(key) {
        ensureMounted(key)
      }
    }
  }

  /// Releases all offscreen live `WKWebView` instances and cached document bundles immediately under memory pressure.
  public func handleMemoryWarning() {
    let toEvict = offscreenLRU
    offscreenLRU.removeAll()
    for key in toEvict {
      evictHost(for: key)
    }
    bundles.removeAll()
    bundleOrder.removeAll()
  }

  // MARK: - Internals

  private func isVisible(_ key: VisualInstanceKey) -> Bool {
    !(inlineTokens[key]?.isEmpty ?? true) || expandedKey == key
  }

  private func allVisibleKeys() -> Set<VisualInstanceKey> {
    var set = Set(inlineTokens.keys)
    if let expandedKey {
      set.insert(expandedKey)
    }
    return set
  }

  private func shouldMount(_ key: VisualInstanceKey) -> Bool {
    showsInteractive(for: key)
  }

  private func ensureMounted(_ key: VisualInstanceKey, traitCollection: UITraitCollection = .current) {
    if let existing = hosts[key] {
      switch existing.state {
      case .loading: stages[key] = .mounting
      case .ready: stages[key] = .ready
      case .failed(let message): stages[key] = .failed(message)
      }
      return
    }
    if case .failed = stages[key] {
      // Stay failed closed until the user explicitly taps Restart/Retry or reconnects.
      return
    }

    let cacheKey = BundleCacheKey(sessionKey: key.sessionKey, visualID: key.visualID)
    if let bundle = cachedBundle(for: cacheKey) {
      mountHost(for: key, bundle: bundle, traitCollection: traitCollection)
      return
    }

    guard let fetcher = fetchers[key.sessionKey] else {
      return
    }

    stages[key] = .loadingDocument
    waitingKeys[cacheKey, default: []].insert(key)

    guard inFlightFetches[cacheKey] == nil else { return }

    inFlightFetches[cacheKey] = Task { @MainActor [weak self] in
      guard let self else { return }
      do throws(VisualFetchError) {
        let bundle = try await fetcher(key.visualID)
        guard !Task.isCancelled else { return }
        self.finishBundleFetch(cacheKey: cacheKey, result: .success(bundle))
      } catch {
        guard !Task.isCancelled else { return }
        self.finishBundleFetch(cacheKey: cacheKey, result: .failure(error))
      }
    }
  }

  private func finishBundleFetch(
    cacheKey: BundleCacheKey,
    result: Result<VisualDocumentBundle, VisualFetchError>
  ) {
    inFlightFetches.removeValue(forKey: cacheKey)
    let waiters = waitingKeys.removeValue(forKey: cacheKey) ?? []

    switch result {
    case .success(let bundle):
      cacheBundle(bundle, for: cacheKey)
      for key in waiters {
        guard shouldMount(key) else {
          if stages[key] == .loadingDocument {
            stages[key] = .idle
          }
          continue
        }
        if isVisible(key) || maxRetainedOffscreen > 0 {
          mountHost(for: key, bundle: bundle, traitCollection: .current)
          if !isVisible(key) {
            moveToOffscreenLRU(key)
          }
        } else {
          stages[key] = .idle
        }
      }
    case .failure(let error):
      for key in waiters {
        stages[key] = .failed(error.message)
      }
    }
  }

  private func mountHost(
    for key: VisualInstanceKey,
    bundle: VisualDocumentBundle,
    traitCollection: UITraitCollection
  ) {
    stages[key] = .mounting
    let host = IsolatedVisualHost(
      bundle: bundle,
      traitCollection: traitCollection,
      ruleCompiler: ruleCompiler
    ) { [weak self] state in
      guard let self else { return }
      switch state {
      case .loading:
        self.stages[key] = .mounting
      case .ready:
        self.stages[key] = .ready
      case .failed(let message):
        self.stages[key] = .failed(message)
        self.hosts.removeValue(forKey: key)?.tearDown()
        self.offscreenLRU.removeAll { $0 == key }
      }
      self.captureReadinessGeneration &+= 1
    }
    host.onCaptureReadinessChange = { [weak self] in
      self?.captureReadinessGeneration &+= 1
    }
    hosts[key] = host
  }

  private func moveToOffscreenLRU(_ key: VisualInstanceKey) {
    offscreenLRU.removeAll { $0 == key }
    offscreenLRU.append(key)
    while offscreenLRU.count > maxRetainedOffscreen {
      let oldest = offscreenLRU.removeFirst()
      evictHost(for: oldest)
    }
  }

  private func evictHost(for key: VisualInstanceKey) {
    offscreenLRU.removeAll { $0 == key }
    if let host = hosts.removeValue(forKey: key) {
      host.tearDown()
    }
    stages.removeValue(forKey: key)
  }

  private func teardownAllHosts() {
    let allHosts = hosts
    hosts.removeAll()
    offscreenLRU.removeAll()
    stages.removeAll()
    for (_, host) in allHosts {
      host.tearDown()
    }
  }

  private func cachedBundle(for key: BundleCacheKey) -> VisualDocumentBundle? {
    guard let bundle = bundles[key] else { return nil }
    bundleOrder.removeAll { $0 == key }
    bundleOrder.append(key)
    return bundle
  }

  private func cacheBundle(_ bundle: VisualDocumentBundle, for key: BundleCacheKey) {
    bundles[key] = bundle
    bundleOrder.removeAll { $0 == key }
    bundleOrder.append(key)
    while bundleOrder.count > maxCachedBundles {
      let oldest = bundleOrder.removeFirst()
      bundles.removeValue(forKey: oldest)
    }
  }
}

extension VisualDisplay {
  /// Stable accessibility identifier suffix for each visual display option.
  var accessibilityKey: String {
    switch self {
    case .interactive: "interactive"
    case .onDemand: "onDemand"
    case .static: "static"
    }
  }
}

extension EnvironmentValues {
  @Entry public var visualLiveStore: VisualLiveStore?
}
