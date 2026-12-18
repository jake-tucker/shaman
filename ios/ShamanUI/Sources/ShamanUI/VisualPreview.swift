import CoreGraphics
import ShamanCore
import SwiftUI
import UIKit

/// Decoded still image held in memory for one published visual in a Session.
public struct LoadedVisualStill: Equatable, Sendable {
  public let image: UIImage
  public let mimeType: String
  public let byteCount: Int
  public let pixelSize: CGSize

  public init(image: UIImage, mimeType: String, byteCount: Int) {
    self.image = image
    self.mimeType = mimeType
    self.byteCount = byteCount
    self.pixelSize = CGSize(
      width: max(image.size.width * image.scale, 1),
      height: max(image.size.height * image.scale, 1))
  }

  public static func == (lhs: Self, rhs: Self) -> Bool {
    lhs.image === rhs.image && lhs.mimeType == rhs.mimeType && lhs.byteCount == rhs.byteCount
      && lhs.pixelSize == rhs.pixelSize
  }
}

/// Pure layout sizing for inline visual preview stages so cards reserve a stable aspect ratio before still bytes arrive
/// and stay legible across narrow portrait phones and compact-height landscape screens.
public enum VisualPreviewLayout {
  public static let minStageHeight: CGFloat = 120
  public static let portraitMaxStageHeight: CGFloat = 280
  public static let compactVerticalMaxStageHeight: CGFloat = 200
  public static let defaultAspectRatio: CGFloat = 16.0 / 10.0

  /// Aspect ratio (`width / height`) derived from the published visual's captured measurements, falling back safely
  /// when older metadata omits dimensions.
  public static func aspectRatio(for preview: VisualPreview) -> CGFloat {
    let width = CGFloat(preview.viewportWidth > 0 ? preview.viewportWidth : preview.contentWidth)
    let height = CGFloat(preview.capturedHeight > 0 ? preview.capturedHeight : preview.contentHeight)
    guard width > 0, height > 0 else { return defaultAspectRatio }
    return min(max(width / height, 0.45), 3.0)
  }

  /// Target inline preview stage height for `availableWidth` and vertical size class.
  public static func stageHeight(
    for preview: VisualPreview,
    availableWidth: CGFloat,
    compactVertical: Bool
  ) -> CGFloat {
    let maxHeight = compactVertical ? compactVerticalMaxStageHeight : portraitMaxStageHeight
    guard availableWidth > 1 else { return min(180, maxHeight) }
    let natural = availableWidth / aspectRatio(for: preview)
    return min(max(natural, minStageHeight), maxHeight)
  }
}

/// Session-scoped bounded loader and LRU cache for published visual still previews fetched through `OpenedSession`.
///
/// Deduplicates concurrent loads per `visualId`, bounds in-flight Pairing requests and decoded in-memory stills,
/// automatically retries transient failures once connectivity or access recovers, and cancels all work when the Session
/// closes.
@MainActor @Observable
public final class VisualStillStore {
  public enum Entry: Equatable {
    case idle
    case loading
    case loaded(LoadedVisualStill)
    case failed(VisualFetchError)
    case decodeFailed(String)
  }

  private let fetchStill: @Sendable (String) async throws(VisualFetchError) -> VisualPayload
  private let decodeImage: @Sendable (Data) async -> UIImage?
  private let maxConcurrentFetches: Int
  private let maxCachedEntries: Int

  private var entries: [String: Entry] = [:]
  @ObservationIgnored private var activeTasks: [String: Task<Void, Never>] = [:]
  @ObservationIgnored private var queuedIDs: [String] = []
  @ObservationIgnored private var cachedOrder: [String] = []
  @ObservationIgnored private var closed = false

  public init(
    maxConcurrentFetches: Int = 3,
    maxCachedEntries: Int = 24,
    decodeImage: (@Sendable (Data) async -> UIImage?)? = nil,
    fetchStill: @escaping @Sendable (String) async throws(VisualFetchError) -> VisualPayload
  ) {
    self.maxConcurrentFetches = max(maxConcurrentFetches, 1)
    self.maxCachedEntries = max(maxCachedEntries, 1)
    self.fetchStill = fetchStill
    self.decodeImage =
      decodeImage
      ?? { data in
        await Task.detached(priority: .userInitiated) {
          UIImage(data: data)
        }.value
      }
  }

  /// Current state for `visualID`.
  public func entry(for visualID: String) -> Entry {
    entries[visualID] ?? .idle
  }

  /// Starts loading `visualID` if it has not yet been requested (or was evicted from the bounded cache).
  public func loadIfNeeded(_ visualID: String) {
    guard !closed else { return }
    switch entry(for: visualID) {
    case .idle:
      enqueue(visualID)
    case .loaded:
      touchCacheOrder(visualID)
    case .loading, .failed, .decodeFailed:
      break
    }
  }

  /// Explicitly retries loading `visualID`, cancelling any stale in-flight request first.
  public func retry(_ visualID: String) {
    guard !closed else { return }
    activeTasks[visualID]?.cancel()
    activeTasks[visualID] = nil
    queuedIDs.removeAll { $0 == visualID }
    enqueue(visualID)
  }

  /// Retries visuals that failed because the owning Server was temporarily unreachable.
  public func retryTransientFailures() {
    guard !closed else { return }
    let targets = entries.compactMap { visualID, state -> String? in
      if case .failed(let error) = state, error.isTransient { return visualID }
      return nil
    }
    for visualID in targets {
      retry(visualID)
    }
  }

  /// Retries visuals that failed while access was paused or withheld once the Server lets this phone read again.
  public func retryForbiddenFailures() {
    guard !closed else { return }
    let targets = entries.compactMap { visualID, state -> String? in
      if case .failed(.Forbidden) = state { return visualID }
      return nil
    }
    for visualID in targets {
      retry(visualID)
    }
  }

  /// Retries transient and paused-access failures after the Session transitions from unread to readable.
  public func retryRecoverableFailures() {
    retryTransientFailures()
    retryForbiddenFailures()
  }

  /// Cancels every in-flight still fetch and drops pending work when the Session closes.
  public func cancelAll() {
    closed = true
    queuedIDs.removeAll()
    for task in activeTasks.values {
      task.cancel()
    }
    activeTasks.removeAll()
  }

  private func enqueue(_ visualID: String) {
    entries[visualID] = .loading
    if !queuedIDs.contains(visualID), activeTasks[visualID] == nil {
      queuedIDs.append(visualID)
    }
    drainQueue()
  }

  private func drainQueue() {
    guard !closed else { return }
    while activeTasks.count < maxConcurrentFetches, !queuedIDs.isEmpty {
      let visualID = queuedIDs.removeFirst()
      guard activeTasks[visualID] == nil else { continue }
      startFetch(visualID)
    }
  }

  private func startFetch(_ visualID: String) {
    let fetch = fetchStill
    let decode = decodeImage
    let task = Task { [weak self] in
      do {
        let payload = try await fetch(visualID)
        guard !Task.isCancelled else { return }
        let bytes = Data(payload.bytes)
        let image = await decode(bytes)
        guard !Task.isCancelled else { return }
        self?.finish(visualID, payload: payload, image: image)
      } catch let error as VisualFetchError {
        guard !Task.isCancelled else { return }
        self?.finish(visualID, error: error)
      } catch {
        guard !Task.isCancelled else { return }
        self?.finish(visualID, error: .Failed(message: visualWords().unreadableImage))
      }
    }
    activeTasks[visualID] = task
  }

  private func finish(_ visualID: String, payload: VisualPayload, image: UIImage?) {
    activeTasks[visualID] = nil
    guard !closed else { return }
    if let image {
      let still = LoadedVisualStill(image: image, mimeType: payload.mimeType, byteCount: payload.bytes.count)
      entries[visualID] = .loaded(still)
      touchCacheOrder(visualID)
      evictOverflowIfNeeded()
    } else {
      entries[visualID] = .decodeFailed(visualWords().unreadableImage)
    }
    drainQueue()
  }

  private func finish(_ visualID: String, error: VisualFetchError) {
    activeTasks[visualID] = nil
    guard !closed else { return }
    entries[visualID] = .failed(error)
    drainQueue()
  }

  private func touchCacheOrder(_ visualID: String) {
    cachedOrder.removeAll { $0 == visualID }
    cachedOrder.append(visualID)
  }

  private func evictOverflowIfNeeded() {
    while cachedOrder.count > maxCachedEntries {
      let evicted = cachedOrder.removeFirst()
      if case .loaded = entries[evicted] {
        entries[evicted] = nil
      }
    }
  }
}

/// Holds weak references to a visual card's Expand `UIButton` candidates so VoiceOver `.screenChanged` focus
/// restoration always lands on the mounted, accessible `UIButton` element after the full viewer dismisses.
@MainActor
final class VisualAnchorBox {
  private struct WeakButton {
    weak var button: UIButton?
  }

  private var buttons: [WeakButton] = []

  func register(_ button: UIButton) {
    buttons.removeAll { $0.button == nil || $0.button === button }
    buttons.append(WeakButton(button: button))
  }

  var accessibilityTarget: UIButton? {
    buttons.removeAll { $0.button == nil }
    return buttons.last(where: {
      guard let button = $0.button else { return false }
      return button.window != nil && !button.isHidden && button.isAccessibilityElement
    })?.button
  }
}

/// Native `UIButton` representable for the inline visual Expand control so VoiceOver focus restoration via
/// `UIAccessibility.post(notification: .screenChanged, argument:)` always lands on a real accessibility element.
struct VisualExpandButton: UIViewRepresentable {
  let title: String
  let accessibilityLabel: String
  let accessibilityHint: String
  let box: VisualAnchorBox
  let action: @MainActor () -> Void

  final class Coordinator {
    var action: @MainActor () -> Void

    init(action: @escaping @MainActor () -> Void) {
      self.action = action
    }

    @MainActor @objc func tapped() {
      action()
    }
  }

  func makeCoordinator() -> Coordinator {
    Coordinator(action: action)
  }

  func makeUIView(context: Context) -> UIButton {
    let button = UIButton(type: .system)
    button.addTarget(context.coordinator, action: #selector(Coordinator.tapped), for: .touchUpInside)
    button.isAccessibilityElement = true
    button.accessibilityIdentifier = "visual.expand"
    button.accessibilityTraits = .button
    button.setContentHuggingPriority(.required, for: .horizontal)
    button.setContentHuggingPriority(.required, for: .vertical)
    button.setContentCompressionResistancePriority(.required, for: .horizontal)
    configure(button)
    box.register(button)
    return button
  }

  func updateUIView(_ uiView: UIButton, context: Context) {
    context.coordinator.action = action
    configure(uiView)
    box.register(uiView)
  }

  func sizeThatFits(_ proposal: ProposedViewSize, uiView: UIButton, context: Context) -> CGSize? {
    uiView.sizeThatFits(
      CGSize(
        width: proposal.width ?? .greatestFiniteMagnitude,
        height: proposal.height ?? .greatestFiniteMagnitude))
  }

  private func configure(_ button: UIButton) {
    var config = UIButton.Configuration.plain()
    config.contentInsets = NSDirectionalEdgeInsets(top: 2, leading: 2, bottom: 2, trailing: 2)
    config.imagePadding = 4
    let base = UIFont.preferredFont(forTextStyle: .caption1)
    let font = UIFont.systemFont(ofSize: base.pointSize, weight: .medium)
    var attributed = AttributedString(title)
    attributed.font = font
    config.attributedTitle = attributed
    config.image = UIImage(
      systemName: "arrow.up.left.and.arrow.down.right",
      withConfiguration: UIImage.SymbolConfiguration(font: font))
    button.configuration = config
    button.accessibilityLabel = accessibilityLabel
    button.accessibilityHint = accessibilityHint
  }
}

/// Inline published visual preview card shown in Conversation and Turn work.
///
/// Always keeps the core-authored title and accessible description readable across loading, interactive, still, and
/// failure states, reserves a stable aspect-ratio frame via `Layout`, honors the device's persisted visual display
/// setting (`Interactive` / `OnDemand` / `Static`), reparents the exact live `WKWebView` into `VisualViewerScreen`
/// without resetting JavaScript state, and restores VoiceOver focus on dismissal.
public struct VisualPreviewCard: View {
  public let preview: VisualPreview
  public let originID: String
  public let stillStore: VisualStillStore
  public var model: String?
  public var sessionKey: String?
  public var bundleFetcher: VisualLiveStore.BundleFetcher?
  public var exportFetcher: VisualExportFetcher?

  @Environment(\.visualViewer) private var environmentViewer
  @Environment(\.visualLiveStore) private var visualLiveStore
  @Environment(\.visualActions) private var visualActions
  @Environment(\.visualStatusStands) private var visualStatusStands
  @Environment(\.verticalSizeClass) private var verticalSizeClass
  @State private var fallbackViewer = VisualViewerCoordinator()
  @State private var actionSession = VisualActionSession()
  @State private var expandAnchor = VisualAnchorBox()
  @State private var inlineToken = UUID()
  @AccessibilityFocusState private var expandFocused: Bool

  public init(
    preview: VisualPreview,
    originID: String,
    stillStore: VisualStillStore,
    model: String? = nil,
    sessionKey: String? = nil,
    bundleFetcher: VisualLiveStore.BundleFetcher? = nil,
    exportFetcher: VisualExportFetcher? = nil
  ) {
    self.preview = preview
    self.originID = originID
    self.stillStore = stillStore
    self.model = model
    self.sessionKey = sessionKey
    self.bundleFetcher = bundleFetcher
    self.exportFetcher = exportFetcher
  }

  private var activeViewer: VisualViewerCoordinator {
    environmentViewer ?? fallbackViewer
  }

  private var instanceKey: VisualInstanceKey? {
    guard visualLiveStore != nil, let sessionKey, bundleFetcher != nil else { return nil }
    return VisualInstanceKey(sessionKey: sessionKey, originID: originID, visualID: preview.visualId)
  }

  private var isExpandedHere: Bool {
    guard let presented = activeViewer.presented else { return false }
    return presented.originID == originID && presented.preview.visualId == preview.visualId
  }

  public var body: some View {
    let words = visualWords()
    let entry = stillStore.entry(for: preview.visualId)
    let liveKey = instanceKey
    let showingLiveStage: Bool =
      if let liveStore = visualLiveStore, let liveKey, liveStore.showsInteractive(for: liveKey) {
        if case .failed = liveStore.stage(for: liveKey) {
          false
        } else {
          true
        }
      } else {
        false
      }

    VStack(alignment: .leading, spacing: 8) {
      if let model {
        Text(verbatim: model)
          .font(.caption)
          .foregroundStyle(.tertiary)
          .accessibilityIdentifier("session.model")
      }

      ViewThatFits(in: .horizontal) {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
          titleText
          Spacer(minLength: 4)
          headerControls(words: words, interactive: showingLiveStage, liveKey: liveKey)
        }
        VStack(alignment: .leading, spacing: 6) {
          titleText
          headerControls(words: words, interactive: showingLiveStage, liveKey: liveKey)
        }
      }

      if actionSession.isBusy || actionSession.statusMessage != nil {
        actionStatusBanner(words: words)
      }

      stage(entry: entry, words: words, liveKey: liveKey)

      if let liveStore = visualLiveStore, let liveKey, liveStore.displayMode != .static {
        inlineInteractiveControls(liveStore: liveStore, key: liveKey, entry: entry, words: words)
      }

      if let note = preview.truncatedNote, case .loaded = entry, !showingLiveStage {
        Text(verbatim: note)
          .font(.caption2)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier("visual.truncatedNote")
      }

      if !preview.description.isEmpty {
        Text(verbatim: preview.description)
          .font(.footnote)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier("visual.description")
      }
    }
    .padding(12)
    .frame(maxWidth: .infinity, alignment: .leading)
    .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 12))
    .overlay(
      RoundedRectangle(cornerRadius: 12)
        .strokeBorder(Color.secondary.opacity(0.18), lineWidth: 1)
    )
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("session.visual")
    .task(id: preview.visualId) {
      stillStore.loadIfNeeded(preview.visualId)
      if let liveStore = visualLiveStore, let sessionKey, let bundleFetcher, let liveKey {
        liveStore.registerSession(sessionKey, fetcher: bundleFetcher)
        liveStore.markInlineVisible(liveKey, token: inlineToken)
      }
    }
    .onAppear {
      if let liveStore = visualLiveStore, let sessionKey, let bundleFetcher, let liveKey {
        liveStore.registerSession(sessionKey, fetcher: bundleFetcher)
        liveStore.markInlineVisible(liveKey, token: inlineToken)
      }
    }
    .onDisappear {
      if let liveStore = visualLiveStore, let liveKey {
        liveStore.markInlineHidden(liveKey, token: inlineToken)
      }
      if actionSession.preparedShare == nil {
        actionSession.cancel()
      }
    }
    .sheet(item: Bindable(actionSession).preparedShare) { prepared in
      VisualShareSheet(prepared: prepared) { outcome in
        actionSession.handleShareOutcome(
          outcome,
          format: prepared.payload.format,
          words: words,
          statusStands: visualStatusStands)
      }
    }
    .onChange(of: activeViewer.focusRequest) { _, request in
      guard let request, request.targetID == originID else { return }
      expandFocused = true
      if let target = expandAnchor.accessibilityTarget {
        UIAccessibility.post(notification: .screenChanged, argument: target)
      }
      activeViewer.consumeFocusRequest(request)
    }
    .fullScreenCover(
      item: Binding(
        get: { environmentViewer == nil ? fallbackViewer.presented : nil },
        set: { value in
          if value == nil {
            fallbackViewer.dismiss()
          }
        }),
      onDismiss: { fallbackViewer.handleCoverDismissed() },
      content: { presentation in
        VisualViewerScreen(presentation: presentation) {
          fallbackViewer.dismiss()
        }
        .environment(\.visualLiveStore, visualLiveStore)
        .environment(\.visualActions, visualActions)
        .environment(\.visualStatusStands, visualStatusStands)
      }
    )
  }

  private var titleText: some View {
    Text(verbatim: preview.title)
      .font(.subheadline.weight(.semibold))
      .fixedSize(horizontal: false, vertical: true)
      .accessibilityIdentifier("visual.title")
  }

  private func canOfferLiveSnapshot(liveKey: VisualInstanceKey?) -> Bool {
    guard let liveStore = visualLiveStore, let liveKey, !isExpandedHere else { return false }
    return VisualActionSession.canOfferLiveSnapshot(
      liveStore: liveStore,
      liveKey: liveKey,
      expanded: false,
      actions: visualActions)
  }

  private func headerControls(words: VisualWords, interactive: Bool, liveKey: VisualInstanceKey?) -> some View {
    let canCaptureLive = canOfferLiveSnapshot(liveKey: liveKey)
    return HStack(alignment: .center, spacing: 8) {
      expandControl(words: words, interactive: interactive)
      if exportFetcher != nil || canCaptureLive {
        actionsMenu(words: words, liveKey: liveKey, canCaptureLive: canCaptureLive)
      }
    }
  }

  private func actionsMenu(
    words: VisualWords,
    liveKey: VisualInstanceKey?,
    canCaptureLive: Bool
  ) -> some View {
    Menu {
      if let exportFetcher {
        Button {
          actionSession.shareHTML(
            preview: preview,
            exportFetcher: exportFetcher,
            actions: visualActions,
            words: words,
            statusStands: visualStatusStands)
        } label: {
          Label(words.shareHtml, systemImage: "square.and.arrow.up")
        }
        .accessibilityHint(words.shareHtmlHint)
        .accessibilityIdentifier("visual.shareHTML")
      }

      if let liveStore = visualLiveStore, let liveKey, canCaptureLive {
        if exportFetcher != nil {
          Divider()
        }
        Button {
          actionSession.copyLiveImage(
            preview: preview,
            liveStore: liveStore,
            liveKey: liveKey,
            expanded: false,
            actions: visualActions,
            words: words,
            statusStands: visualStatusStands)
        } label: {
          Label(words.copyImage, systemImage: "doc.on.doc")
        }
        .accessibilityHint(words.copyImageHint)
        .accessibilityIdentifier("visual.copyImage")

        Button {
          actionSession.shareLivePNG(
            preview: preview,
            liveStore: liveStore,
            liveKey: liveKey,
            expanded: false,
            actions: visualActions,
            words: words,
            statusStands: visualStatusStands)
        } label: {
          Label(words.sharePng, systemImage: "photo")
        }
        .accessibilityHint(words.sharePngHint)
        .accessibilityIdentifier("visual.sharePNG")
      }
    } label: {
      Image(systemName: "ellipsis.circle")
        .font(.subheadline)
        .padding(.vertical, 2)
        .padding(.horizontal, 4)
        .contentShape(Rectangle())
    }
    .disabled(actionSession.isBusy)
    .accessibilityLabel("\(words.moreActions), \(preview.title)")
    .accessibilityIdentifier("visual.actions")
  }

  @ViewBuilder
  private func actionStatusBanner(words: VisualWords) -> some View {
    if let busy = actionSession.busyMessage {
      HStack(spacing: 8) {
        ProgressView()
          .controlSize(.small)
        Text(verbatim: busy)
          .font(.caption)
          .foregroundStyle(.secondary)
      }
      .padding(.horizontal, 10)
      .padding(.vertical, 6)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
      .accessibilityElement(children: .combine)
      .accessibilityIdentifier("visual.status")
    } else if let message = actionSession.statusMessage {
      VStack(alignment: .leading, spacing: 6) {
        Text(verbatim: message)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier("visual.status")
        if actionSession.statusKind == .captureFailed, let exportFetcher {
          Button {
            actionSession.shareHTML(
              preview: preview,
              exportFetcher: exportFetcher,
              actions: visualActions,
              words: words,
              statusStands: visualStatusStands)
          } label: {
            Label(words.shareHtml, systemImage: "square.and.arrow.up")
              .font(.caption.weight(.medium))
          }
          .buttonStyle(.bordered)
          .controlSize(.small)
          .accessibilityHint(words.shareHtmlHint)
          .accessibilityIdentifier("visual.captureFallbackHTML")
        }
      }
      .padding(.horizontal, 10)
      .padding(.vertical, 8)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
    }
  }

  private func expandControl(words: VisualWords, interactive: Bool) -> some View {
    VisualExpandButton(
      title: words.expand,
      accessibilityLabel: preview.expandLabel,
      accessibilityHint: interactive ? words.expandInteractiveHint : words.expandHint,
      box: expandAnchor,
      action: openViewer
    )
    .accessibilityFocused($expandFocused)
  }

  @ViewBuilder
  private func stage(entry: VisualStillStore.Entry, words: VisualWords, liveKey: VisualInstanceKey?) -> some View {
    let compactVertical = verticalSizeClass == .compact
    if let liveStore = visualLiveStore, let liveKey, liveStore.showsInteractive(for: liveKey) {
      let liveStage = liveStore.stage(for: liveKey)
      switch liveStage {
      case .ready, .mounting:
        if let host = liveStore.host(for: liveKey), !isExpandedHere, !liveStore.isExpanded(liveKey) {
          VisualPreviewStageLayout(preview: preview, compactVertical: compactVertical) {
            ZStack {
              if liveStage != .ready {
                stillBackdrop(entry: entry, loadingText: words.loadingInteractive)
              }
              VisualWebViewRepresentable(
                host: host,
                scrollInteractive: liveStore.isInlineScrollInteractive(for: liveKey)
              )
              .opacity(liveStage == .ready ? 1 : 0.01)
            }
            .clipShape(RoundedRectangle(cornerRadius: 8))
            .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
            .accessibilityIdentifier("visual.interactive")
          }
        } else {
          // While expanded in the full-screen viewer, the modal owns the live WKWebView so the inline slot keeps a
          // stable placeholder without stealing the view back.
          stillStage(entry: entry, words: words, compactVertical: compactVertical)
        }

      case .idle, .loadingDocument:
        VisualPreviewStageLayout(preview: preview, compactVertical: compactVertical) {
          stillBackdrop(entry: entry, loadingText: words.loadingInteractive)
            .clipShape(RoundedRectangle(cornerRadius: 8))
            .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
            .accessibilityIdentifier("visual.loading")
        }

      case .failed(let message):
        VStack(alignment: .leading, spacing: 8) {
          stillStage(entry: entry, words: words, compactVertical: compactVertical)
          if case .loaded = entry {
            interactiveFallbackBanner(message: message, liveStore: liveStore, key: liveKey, words: words)
          }
        }
      }
    } else {
      stillStage(entry: entry, words: words, compactVertical: compactVertical)
    }
  }

  @ViewBuilder
  private func stillBackdrop(entry: VisualStillStore.Entry, loadingText: String) -> some View {
    switch entry {
    case .loaded(let still):
      ZStack {
        Image(uiImage: still.image)
          .resizable()
          .aspectRatio(contentMode: .fit)
          .frame(maxWidth: .infinity, maxHeight: .infinity)
        ProgressView()
          .padding(8)
          .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 8))
      }
    default:
      VStack(spacing: 8) {
        ProgressView()
          .controlSize(.regular)
        Text(verbatim: loadingText)
          .font(.caption)
          .foregroundStyle(.secondary)
      }
      .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
  }

  @ViewBuilder
  private func stillStage(entry: VisualStillStore.Entry, words: VisualWords, compactVertical: Bool) -> some View {
    switch entry {
    case .idle, .loading:
      VisualPreviewStageLayout(preview: preview, compactVertical: compactVertical) {
        VStack(spacing: 8) {
          ProgressView()
            .controlSize(.regular)
          Text(verbatim: words.loading)
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("visual.loading")
      }

    case .loaded(let still):
      VisualPreviewStageLayout(preview: preview, compactVertical: compactVertical) {
        Button(action: openViewer) {
          Image(uiImage: still.image)
            .resizable()
            .aspectRatio(contentMode: .fit)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipShape(RoundedRectangle(cornerRadius: 8))
        }
        .buttonStyle(.plain)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
        .accessibilityLabel(preview.title)
        .accessibilityValue(preview.description)
        .accessibilityHint(words.expandHint)
        .accessibilityAddTraits(.isImage)
        .accessibilityIdentifier("visual.still")
      }

    case .failed(let error):
      failureView(
        symbol: failureSymbol(for: error),
        message: error.message,
        canRetry: error.canRetry,
        words: words)

    case .decodeFailed(let message):
      failureView(
        symbol: "exclamationmark.triangle",
        message: message,
        canRetry: false,
        words: words)
    }
  }

  @ViewBuilder
  private func inlineInteractiveControls(
    liveStore: VisualLiveStore,
    key: VisualInstanceKey,
    entry: VisualStillStore.Entry,
    words: VisualWords
  ) -> some View {
    if liveStore.needsOnDemandActivation(for: key) {
      Button {
        liveStore.activateInteractive(key)
      } label: {
        Label(words.loadInteractive, systemImage: "play.circle")
          .font(.caption.weight(.medium))
      }
      .buttonStyle(.bordered)
      .controlSize(.small)
      .accessibilityHint(words.loadInteractiveHint)
      .accessibilityIdentifier("visual.loadInteractive")
    } else if liveStore.isShowingStillByChoice(for: key) {
      Button {
        liveStore.activateInteractive(key)
      } label: {
        Label(words.showInteractive, systemImage: "sparkles.rectangle.stack")
          .font(.caption.weight(.medium))
      }
      .buttonStyle(.bordered)
      .controlSize(.small)
      .accessibilityHint(words.showInteractiveHint)
      .accessibilityIdentifier("visual.showInteractive")
    } else if liveStore.showsInteractive(for: key) {
      let liveStage = liveStore.stage(for: key)
      if case .failed = liveStage {
        EmptyView()
      } else {
        ScrollView(.horizontal, showsIndicators: false) {
          HStack(spacing: 8) {
            let scrollActive = liveStore.isInlineScrollInteractive(for: key)
            Button {
              liveStore.setInlineScrollInteractive(!scrollActive, for: key)
            } label: {
              Label(
                scrollActive ? words.scrollConversation : words.interactInline,
                systemImage: scrollActive ? "hand.draw.fill" : "hand.tap"
              )
              .font(.caption.weight(.medium))
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityHint(scrollActive ? words.scrollConversationHint : words.interactInlineHint)
            .accessibilityIdentifier("visual.inlineInteract")

            Button {
              liveStore.showStill(key)
            } label: {
              Label(words.showStill, systemImage: "photo")
                .font(.caption.weight(.medium))
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityHint(words.showStillHint)
            .accessibilityIdentifier("visual.showStill")

            Button {
              liveStore.restart(key)
            } label: {
              Label(words.restart, systemImage: "arrow.clockwise")
                .font(.caption.weight(.medium))
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityHint(words.restartHint)
            .accessibilityIdentifier("visual.restart")
          }
        }
      }
    }
  }

  private func interactiveFallbackBanner(
    message: String,
    liveStore: VisualLiveStore,
    key: VisualInstanceKey,
    words: VisualWords
  ) -> some View {
    HStack(alignment: .center, spacing: 8) {
      Label {
        Text(verbatim: message)
          .font(.caption)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
      } icon: {
        Image(systemName: "exclamationmark.triangle")
          .foregroundStyle(.secondary)
      }
      .accessibilityIdentifier("visual.interactiveError")

      Spacer(minLength: 4)

      Button {
        liveStore.restart(key)
      } label: {
        Text(verbatim: words.restart)
          .font(.caption.weight(.medium))
      }
      .buttonStyle(.bordered)
      .controlSize(.small)
      .accessibilityHint(words.restartHint)
      .accessibilityIdentifier("visual.restart")
    }
    .padding(8)
    .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
  }

  private func failureView(
    symbol: String,
    message: String,
    canRetry: Bool,
    words: VisualWords
  ) -> some View {
    VStack(alignment: .leading, spacing: 8) {
      Label {
        Text(verbatim: message)
          .font(.footnote)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
      } icon: {
        Image(systemName: symbol)
          .foregroundStyle(.secondary)
      }
      .accessibilityIdentifier("visual.error")

      if canRetry {
        Button {
          stillStore.retry(preview.visualId)
          if let liveStore = visualLiveStore, let key = instanceKey {
            liveStore.restart(key)
          }
        } label: {
          Label(words.retry, systemImage: "arrow.clockwise")
            .font(.caption.weight(.medium))
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .accessibilityHint(words.retryHint)
        .accessibilityIdentifier("visual.retry")
      }
    }
    .padding(10)
    .frame(maxWidth: .infinity, alignment: .leading)
    .background(Color(.tertiarySystemBackground), in: RoundedRectangle(cornerRadius: 8))
  }

  private func failureSymbol(for error: VisualFetchError) -> String {
    switch error {
    case .Forbidden: "lock"
    case .Behind: "arrow.down.app"
    case .Unreachable: "wifi.exclamationmark"
    case .NotFound, .TooLarge, .Failed: "exclamationmark.triangle"
    }
  }

  private func openViewer() {
    activeViewer.open(
      originID: originID,
      preview: preview,
      stillStore: stillStore,
      sessionKey: sessionKey,
      bundleFetcher: bundleFetcher,
      exportFetcher: exportFetcher)
  }
}

/// Sizes a visual preview stage synchronously from the proposed row width so loading placeholders and loaded stills
/// hold the exact same clamped aspect-ratio box on the first layout pass without storing width in `@State`.
private struct VisualPreviewStageLayout: Layout {
  let preview: VisualPreview
  let compactVertical: Bool

  func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
    let width = proposal.width ?? 320
    let height = VisualPreviewLayout.stageHeight(
      for: preview,
      availableWidth: width,
      compactVertical: compactVertical)
    return CGSize(width: width, height: height)
  }

  func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
    let size = ProposedViewSize(width: bounds.width, height: bounds.height)
    for subview in subviews {
      subview.place(at: bounds.origin, proposal: size)
    }
  }
}
