import CoreGraphics
import ShamanCore
import SwiftUI
import UIKit

/// One expanded published visual presented in the full viewer (interactive live `WKWebView` or still pan/zoom).
public struct VisualViewerPresentation: Identifiable, Equatable {
  public let id = UUID()
  /// Stable ID of the inline visual card that opened the viewer, used to restore VoiceOver focus on dismissal.
  public let originID: String
  public let preview: VisualPreview
  public let stillStore: VisualStillStore
  public let sessionKey: String?
  public let bundleFetcher: VisualLiveStore.BundleFetcher?
  public let exportFetcher: VisualExportFetcher?

  public init(
    originID: String,
    preview: VisualPreview,
    stillStore: VisualStillStore,
    sessionKey: String? = nil,
    bundleFetcher: VisualLiveStore.BundleFetcher? = nil,
    exportFetcher: VisualExportFetcher? = nil
  ) {
    self.originID = originID
    self.preview = preview
    self.stillStore = stillStore
    self.sessionKey = sessionKey
    self.bundleFetcher = bundleFetcher
    self.exportFetcher = exportFetcher
  }

  public static func == (lhs: Self, rhs: Self) -> Bool {
    lhs.id == rhs.id && lhs.originID == rhs.originID && lhs.preview == rhs.preview
      && lhs.stillStore === rhs.stillStore && lhs.sessionKey == rhs.sessionKey
  }
}

/// Window- or screen-scoped coordinator that presents the expanded published visual viewer above `Columns` (surviving
/// `ConversationList` cell reuse and portrait/landscape split-view transitions) and requests VoiceOver focus
/// restoration back to the originating visual card when the viewer closes.
@MainActor @Observable
public final class VisualViewerCoordinator {
  public struct FocusRequest: Equatable {
    public let targetID: String
    public let generation: UInt64
  }

  public var presented: VisualViewerPresentation?
  public private(set) var focusRequest: FocusRequest?
  @ObservationIgnored private var generation: UInt64 = 0
  @ObservationIgnored private var pendingOriginID: String?

  public init() {}

  public func open(
    originID: String,
    preview: VisualPreview,
    stillStore: VisualStillStore,
    sessionKey: String? = nil,
    bundleFetcher: VisualLiveStore.BundleFetcher? = nil,
    exportFetcher: VisualExportFetcher? = nil
  ) {
    pendingOriginID = originID
    presented = VisualViewerPresentation(
      originID: originID,
      preview: preview,
      stillStore: stillStore,
      sessionKey: sessionKey,
      bundleFetcher: bundleFetcher,
      exportFetcher: exportFetcher)
  }

  public func dismiss() {
    guard let current = presented else { return }
    pendingOriginID = current.originID
    presented = nil
  }

  /// Called from `.fullScreenCover`'s `onDismiss` once the modal has left the screen so VoiceOver focus snaps cleanly
  /// back to the originating visual's expand control.
  public func handleCoverDismissed() {
    guard let origin = pendingOriginID else { return }
    pendingOriginID = nil
    scheduleFocusReturn(for: origin)
  }

  public func consumeFocusRequest(_ request: FocusRequest) {
    if focusRequest == request {
      focusRequest = nil
    }
  }

  private func scheduleFocusReturn(for originID: String) {
    generation &+= 1
    focusRequest = FocusRequest(targetID: originID, generation: generation)
  }
}

extension EnvironmentValues {
  @Entry var visualViewer: VisualViewerCoordinator?
}

/// Full-screen viewer for one published visual, presenting either the exact reparented isolated live `WKWebView`
/// (preserving DOM/JS state across expansion, dismissal, and rotation) or the pan/pinch/zoom still viewer, with
/// accessible title, description, Show still / Show interactive / Restart / Return to conversation controls, and
/// fail-closed fallback.
public struct VisualViewerScreen: View {
  public let presentation: VisualViewerPresentation
  public let onDismiss: () -> Void

  @Environment(\.verticalSizeClass) private var verticalSizeClass
  @Environment(\.visualLiveStore) private var visualLiveStore
  @Environment(\.visualActions) private var visualActions
  @Environment(\.visualStatusStands) private var visualStatusStands
  @State private var viewport: MermaidViewport
  @State private var actionSession = VisualActionSession()
  @State private var liveDrag: CGSize = .zero
  @State private var livePinch: CGFloat = 1.0

  public init(presentation: VisualViewerPresentation, onDismiss: @escaping () -> Void) {
    self.presentation = presentation
    self.onDismiss = onDismiss
    let initialWidth = CGFloat(
      presentation.preview.viewportWidth > 0 ? presentation.preview.viewportWidth : 800)
    let initialHeight = CGFloat(
      presentation.preview.capturedHeight > 0 ? presentation.preview.capturedHeight : 500)
    _viewport = State(initialValue: MermaidViewport(contentSize: CGSize(width: initialWidth, height: initialHeight)))
  }

  private var instanceKey: VisualInstanceKey? {
    guard visualLiveStore != nil, let sessionKey = presentation.sessionKey, presentation.bundleFetcher != nil else {
      return nil
    }
    return VisualInstanceKey(
      sessionKey: sessionKey,
      originID: presentation.originID,
      visualID: presentation.preview.visualId)
  }

  private func isPresentingInteractive(liveKey: VisualInstanceKey?) -> Bool {
    guard let liveStore = visualLiveStore, let liveKey else { return false }
    guard liveStore.showsInteractive(for: liveKey) else { return false }
    if case .failed = liveStore.stage(for: liveKey) {
      return false
    }
    return true
  }

  public var body: some View {
    let words = visualWords()
    let preview = presentation.preview
    let entry = presentation.stillStore.entry(for: preview.visualId)
    let liveKey = instanceKey
    let interactiveActive = isPresentingInteractive(liveKey: liveKey)
    let canCaptureLive: Bool =
      if let liveStore = visualLiveStore, let liveKey {
        VisualActionSession.canOfferLiveSnapshot(
          liveStore: liveStore,
          liveKey: liveKey,
          expanded: true,
          actions: visualActions)
      } else {
        false
      }

    NavigationStack {
      VStack(spacing: 0) {
        if actionSession.isBusy || actionSession.statusMessage != nil {
          viewerStatusBanner(words: words)
          Divider()
        }

        if verticalSizeClass == .compact && hasDescriptionPanel(entry: entry, interactiveActive: interactiveActive) {
          HStack(spacing: 0) {
            viewerStage(entry: entry, words: words, liveKey: liveKey)
              .frame(maxWidth: .infinity, maxHeight: .infinity)
            Divider()
            descriptionPanel(entry: entry, words: words, compactLandscape: true, interactiveActive: interactiveActive)
              .frame(width: 240)
          }
          .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
          viewerStage(entry: entry, words: words, liveKey: liveKey)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
          if hasDescriptionPanel(entry: entry, interactiveActive: interactiveActive) {
            Divider()
            descriptionPanel(entry: entry, words: words, compactLandscape: false, interactiveActive: interactiveActive)
          }
        }

        if interactiveActive {
          Divider()
          interactiveControlBar(liveKey: liveKey, words: words)
        } else if case .loaded = entry {
          Divider()
          controlBar(liveKey: liveKey, words: words)
        } else if let liveStore = visualLiveStore, let liveKey, liveStore.displayMode != .static {
          Divider()
          stillFallbackActionBar(liveStore: liveStore, liveKey: liveKey, words: words)
        }
      }
      .background(Color(.systemBackground))
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .topBarLeading) {
          Button(action: onDismiss) {
            Label(words.returnToConversation, systemImage: "chevron.backward")
          }
          .keyboardShortcut(.escape, modifiers: [])
          .accessibilityIdentifier("visual.viewer.close")
        }
        ToolbarItem(placement: .principal) {
          Text(verbatim: preview.title)
            .font(.headline)
            .lineLimit(1)
            .accessibilityAddTraits(.isHeader)
            .accessibilityIdentifier("visual.viewer.title")
        }
        if presentation.exportFetcher != nil || canCaptureLive {
          ToolbarItem(placement: .topBarTrailing) {
            viewerActionsMenu(words: words, liveKey: liveKey, canCaptureLive: canCaptureLive)
          }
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
      .onAppear {
        if let liveStore = visualLiveStore,
          let sessionKey = presentation.sessionKey,
          let bundleFetcher = presentation.bundleFetcher,
          let liveKey
        {
          liveStore.registerSession(sessionKey, fetcher: bundleFetcher)
          liveStore.markExpanded(liveKey)
        }
      }
      .task(id: preview.visualId) {
        presentation.stillStore.loadIfNeeded(preview.visualId)
        if let liveStore = visualLiveStore,
          let sessionKey = presentation.sessionKey,
          let bundleFetcher = presentation.bundleFetcher,
          let liveKey
        {
          liveStore.registerSession(sessionKey, fetcher: bundleFetcher)
          liveStore.markExpanded(liveKey)
        }
      }
      .onDisappear {
        actionSession.cancel()
        if let liveStore = visualLiveStore, let liveKey {
          liveStore.markCollapsed(liveKey)
        }
      }
    }
    .accessibilityIdentifier("visual.viewer")
  }

  private func viewerActionsMenu(
    words: VisualWords,
    liveKey: VisualInstanceKey?,
    canCaptureLive: Bool
  ) -> some View {
    Menu {
      if let exportFetcher = presentation.exportFetcher {
        Button {
          actionSession.shareHTML(
            preview: presentation.preview,
            exportFetcher: exportFetcher,
            actions: visualActions,
            words: words,
            statusStands: visualStatusStands)
        } label: {
          Label(words.shareHtml, systemImage: "square.and.arrow.up")
        }
        .accessibilityHint(words.shareHtmlHint)
        .accessibilityIdentifier("visual.viewer.shareHTML")
      }

      if let liveStore = visualLiveStore, let liveKey, canCaptureLive {
        if presentation.exportFetcher != nil {
          Divider()
        }
        Button {
          actionSession.copyLiveImage(
            preview: presentation.preview,
            liveStore: liveStore,
            liveKey: liveKey,
            expanded: true,
            actions: visualActions,
            words: words,
            statusStands: visualStatusStands)
        } label: {
          Label(words.copyImage, systemImage: "doc.on.doc")
        }
        .accessibilityHint(words.copyImageHint)
        .accessibilityIdentifier("visual.viewer.copyImage")

        Button {
          actionSession.shareLivePNG(
            preview: presentation.preview,
            liveStore: liveStore,
            liveKey: liveKey,
            expanded: true,
            actions: visualActions,
            words: words,
            statusStands: visualStatusStands)
        } label: {
          Label(words.sharePng, systemImage: "photo")
        }
        .accessibilityHint(words.sharePngHint)
        .accessibilityIdentifier("visual.viewer.sharePNG")
      }
    } label: {
      Image(systemName: "ellipsis.circle")
    }
    .disabled(actionSession.isBusy)
    .accessibilityLabel(words.moreActions)
    .accessibilityIdentifier("visual.viewer.actions")
  }

  @ViewBuilder
  private func viewerStatusBanner(words: VisualWords) -> some View {
    if let busy = actionSession.busyMessage {
      HStack(spacing: 8) {
        ProgressView()
          .controlSize(.small)
        Text(verbatim: busy)
          .font(.footnote)
          .foregroundStyle(.secondary)
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 8)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(Color(.secondarySystemBackground))
      .accessibilityElement(children: .combine)
      .accessibilityIdentifier("visual.viewer.status")
    } else if let message = actionSession.statusMessage {
      HStack(alignment: .center, spacing: 10) {
        Text(verbatim: message)
          .font(.footnote)
          .foregroundStyle(.secondary)
          .fixedSize(horizontal: false, vertical: true)
          .accessibilityIdentifier("visual.viewer.status")
        Spacer(minLength: 4)
        if actionSession.statusKind == .captureFailed, let exportFetcher = presentation.exportFetcher {
          Button {
            actionSession.shareHTML(
              preview: presentation.preview,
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
          .accessibilityIdentifier("visual.viewer.captureFallbackHTML")
        }
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 8)
      .frame(maxWidth: .infinity, alignment: .leading)
      .background(Color(.secondarySystemBackground))
    }
  }

  private func hasDescriptionPanel(entry: VisualStillStore.Entry, interactiveActive: Bool) -> Bool {
    !presentation.preview.description.isEmpty
      || (!interactiveActive && presentation.preview.truncatedNote != nil && isLoaded(entry))
  }

  private func isLoaded(_ entry: VisualStillStore.Entry) -> Bool {
    if case .loaded = entry { return true }
    return false
  }

  @ViewBuilder
  private func viewerStage(
    entry: VisualStillStore.Entry,
    words: VisualWords,
    liveKey: VisualInstanceKey?
  ) -> some View {
    if let liveStore = visualLiveStore, let liveKey, liveStore.showsInteractive(for: liveKey) {
      let liveStage = liveStore.stage(for: liveKey)
      switch liveStage {
      case .ready, .mounting:
        if let host = liveStore.host(for: liveKey) {
          ZStack {
            if liveStage != .ready {
              VStack(spacing: 12) {
                ProgressView()
                  .controlSize(.large)
                Text(verbatim: words.loadingInteractive)
                  .font(.subheadline)
                  .foregroundStyle(.secondary)
              }
              .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            VisualWebViewRepresentable(host: host, scrollInteractive: true)
              .opacity(liveStage == .ready ? 1 : 0.01)
          }
          .background(Color(.systemBackground))
          .accessibilityIdentifier("visual.viewer.interactive")
        } else {
          viewerInteractiveLoading(words: words)
        }

      case .idle, .loadingDocument:
        viewerInteractiveLoading(words: words)

      case .failed(let message):
        VStack(spacing: 0) {
          HStack(spacing: 10) {
            Label {
              Text(verbatim: message)
                .font(.footnote)
                .foregroundStyle(.secondary)
            } icon: {
              Image(systemName: "exclamationmark.triangle")
                .foregroundStyle(.secondary)
            }
            .accessibilityIdentifier("visual.viewer.interactiveError")
            Spacer(minLength: 8)
            Button(words.restart) {
              liveStore.restart(liveKey)
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityHint(words.restartHint)
            .accessibilityIdentifier("visual.viewer.restart")
          }
          .padding(.horizontal, 16)
          .padding(.vertical, 8)
          .background(Color(.secondarySystemBackground))
          Divider()
          viewerCanvas(entry: entry, words: words)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
      }
    } else {
      viewerCanvas(entry: entry, words: words)
    }
  }

  private func viewerInteractiveLoading(words: VisualWords) -> some View {
    VStack(spacing: 12) {
      ProgressView()
        .controlSize(.large)
      Text(verbatim: words.loadingInteractive)
        .font(.subheadline)
        .foregroundStyle(.secondary)
    }
    .frame(maxWidth: .infinity, maxHeight: .infinity)
    .accessibilityElement(children: .combine)
    .accessibilityIdentifier("visual.viewer.loading")
  }

  @ViewBuilder
  private func viewerCanvas(entry: VisualStillStore.Entry, words: VisualWords) -> some View {
    switch entry {
    case .idle, .loading:
      VStack(spacing: 12) {
        ProgressView()
          .controlSize(.large)
        Text(verbatim: words.loading)
          .font(.subheadline)
          .foregroundStyle(.secondary)
      }
      .frame(maxWidth: .infinity, maxHeight: .infinity)
      .accessibilityElement(children: .combine)
      .accessibilityIdentifier("visual.viewer.loading")

    case .loaded(let still):
      GeometryReader { proxy in
        let live = viewport.preview(pinchScale: livePinch, dragTranslation: liveDrag)
        let baseSize = still.image.size
        ZStack {
          Color(.secondarySystemBackground)
          Image(uiImage: still.image)
            .resizable()
            .aspectRatio(contentMode: .fit)
            .frame(width: max(baseSize.width, 1), height: max(baseSize.height, 1))
            .scaleEffect(live.zoom)
            .offset(live.offset)
        }
        .frame(width: proxy.size.width, height: proxy.size.height)
        .clipped()
        .contentShape(Rectangle())
        .gesture(
          DragGesture(minimumDistance: 2)
            .onChanged { value in
              liveDrag = value.translation
            }
            .onEnded { value in
              viewport.pan(by: value.translation)
              liveDrag = .zero
            }
        )
        .simultaneousGesture(
          MagnifyGesture()
            .onChanged { value in
              livePinch = value.magnification
            }
            .onEnded { value in
              viewport.setZoom(viewport.zoom * value.magnification)
              livePinch = 1.0
            }
        )
        .onTapGesture(count: 2) {
          if viewport.isFitted {
            viewport.reset()
          } else {
            viewport.fit()
          }
        }
        .onAppear {
          viewport.updateContentSize(CGSize(width: max(baseSize.width, 1), height: max(baseSize.height, 1)))
          viewport.resizeViewport(to: proxy.size)
        }
        .onChange(of: proxy.size) { _, newSize in
          viewport.resizeViewport(to: newSize)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(presentation.preview.title)
        .accessibilityValue(
          visualViewportDescription(
            zoomPercent: Int32(viewport.zoomPercent),
            offsetX: Int32(viewport.offset.width.rounded()),
            offsetY: Int32(viewport.offset.height.rounded()),
            description: presentation.preview.description)
        )
        .accessibilityHint(words.viewerHint)
        .accessibilityAddTraits(.isImage)
        .accessibilityIdentifier("visual.viewer.canvas")
        .accessibilityAdjustableAction { direction in
          switch direction {
          case .increment: viewport.zoomIn()
          case .decrement: viewport.zoomOut()
          @unknown default: break
          }
        }
        .accessibilityAction(named: words.panLeft) { viewport.panLeft() }
        .accessibilityAction(named: words.panRight) { viewport.panRight() }
        .accessibilityAction(named: words.panUp) { viewport.panUp() }
        .accessibilityAction(named: words.panDown) { viewport.panDown() }
        .accessibilityAction(named: words.fit) { viewport.fit() }
        .accessibilityAction(named: words.reset) { viewport.reset() }
      }

    case .failed(let error):
      viewerFailure(
        symbol: failureSymbol(for: error),
        message: error.message,
        canRetry: error.canRetry,
        words: words)

    case .decodeFailed(let message):
      viewerFailure(
        symbol: "exclamationmark.triangle",
        message: message,
        canRetry: false,
        words: words)
    }
  }

  private func viewerFailure(
    symbol: String,
    message: String,
    canRetry: Bool,
    words: VisualWords
  ) -> some View {
    VStack(spacing: 12) {
      Image(systemName: symbol)
        .font(.largeTitle)
        .foregroundStyle(.secondary)
        .accessibilityHidden(true)
      Text(verbatim: message)
        .font(.body)
        .foregroundStyle(.secondary)
        .multilineTextAlignment(.center)
        .frame(maxWidth: 320)
        .accessibilityIdentifier("visual.viewer.error")
      if canRetry {
        Button {
          presentation.stillStore.retry(presentation.preview.visualId)
        } label: {
          Label(words.retry, systemImage: "arrow.clockwise")
        }
        .buttonStyle(.borderedProminent)
        .accessibilityHint(words.retryHint)
        .accessibilityIdentifier("visual.viewer.retry")
      }
    }
    .padding(24)
    .frame(maxWidth: .infinity, maxHeight: .infinity)
  }

  private func descriptionPanel(
    entry: VisualStillStore.Entry,
    words: VisualWords,
    compactLandscape: Bool,
    interactiveActive: Bool
  ) -> some View {
    ScrollView {
      VStack(alignment: .leading, spacing: 6) {
        Text(verbatim: words.descriptionHeading)
          .font(.caption.weight(.semibold))
          .foregroundStyle(.secondary)
          .accessibilityAddTraits(.isHeader)
        if !presentation.preview.description.isEmpty {
          Text(verbatim: presentation.preview.description)
            .font(.footnote)
            .foregroundStyle(.primary)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier("visual.viewer.description")
        }
        if !interactiveActive, let note = presentation.preview.truncatedNote, isLoaded(entry) {
          Text(verbatim: note)
            .font(.caption2)
            .foregroundStyle(.secondary)
            .accessibilityIdentifier("visual.viewer.truncatedNote")
        }
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 10)
      .frame(maxWidth: .infinity, alignment: .leading)
    }
    .frame(maxHeight: compactLandscape ? .infinity : 132)
    .background(Color(.systemBackground))
  }

  private func interactiveControlBar(liveKey: VisualInstanceKey?, words: VisualWords) -> some View {
    ScrollView(.horizontal, showsIndicators: false) {
      HStack(spacing: 10) {
        if let liveStore = visualLiveStore, let liveKey {
          Button {
            liveStore.showStill(liveKey)
          } label: {
            Label(words.showStill, systemImage: "photo")
          }
          .buttonStyle(.bordered)
          .controlSize(.small)
          .accessibilityHint(words.showStillHint)
          .accessibilityIdentifier("visual.viewer.showStill")

          Button {
            liveStore.restart(liveKey)
          } label: {
            Label(words.restart, systemImage: "arrow.clockwise")
          }
          .buttonStyle(.bordered)
          .controlSize(.small)
          .accessibilityHint(words.restartHint)
          .accessibilityIdentifier("visual.viewer.restart")
        }
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 8)
    }
    .background(Color(.systemBackground))
  }

  private func stillFallbackActionBar(
    liveStore: VisualLiveStore,
    liveKey: VisualInstanceKey,
    words: VisualWords
  ) -> some View {
    ScrollView(.horizontal, showsIndicators: false) {
      HStack(spacing: 10) {
        if liveStore.needsOnDemandActivation(for: liveKey) {
          Button {
            liveStore.activateInteractive(liveKey)
          } label: {
            Label(words.loadInteractive, systemImage: "play.circle")
          }
          .buttonStyle(.bordered)
          .controlSize(.small)
          .accessibilityHint(words.loadInteractiveHint)
          .accessibilityIdentifier("visual.viewer.loadInteractive")
        } else {
          Button {
            liveStore.activateInteractive(liveKey)
          } label: {
            Label(words.showInteractive, systemImage: "sparkles.rectangle.stack")
          }
          .buttonStyle(.bordered)
          .controlSize(.small)
          .accessibilityHint(words.showInteractiveHint)
          .accessibilityIdentifier("visual.viewer.showInteractive")
        }
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 8)
    }
    .background(Color(.systemBackground))
  }

  private func controlBar(liveKey: VisualInstanceKey?, words: VisualWords) -> some View {
    ScrollView(.horizontal, showsIndicators: false) {
      HStack(spacing: 10) {
        if let liveStore = visualLiveStore, let liveKey, liveStore.displayMode != .static {
          if liveStore.needsOnDemandActivation(for: liveKey) {
            Button {
              liveStore.activateInteractive(liveKey)
            } label: {
              Label(words.loadInteractive, systemImage: "play.circle")
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityHint(words.loadInteractiveHint)
            .accessibilityIdentifier("visual.viewer.loadInteractive")
          } else {
            Button {
              liveStore.activateInteractive(liveKey)
            } label: {
              Label(words.showInteractive, systemImage: "sparkles.rectangle.stack")
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .accessibilityHint(words.showInteractiveHint)
            .accessibilityIdentifier("visual.viewer.showInteractive")
          }

          Divider()
            .frame(height: 18)
        }

        Button {
          viewport.zoomOut()
        } label: {
          Image(systemName: "minus.magnifyingglass")
            .frame(minWidth: 32, minHeight: 32)
        }
        .disabled(!viewport.canZoomOut)
        .accessibilityLabel(words.zoomOut)
        .accessibilityIdentifier("visual.viewer.zoomOut")

        Text(verbatim: visualZoomPercent(zoomPercent: Int32(viewport.zoomPercent)))
          .font(.caption.monospacedDigit())
          .foregroundStyle(.secondary)
          .frame(minWidth: 44)
          .accessibilityIdentifier("visual.viewer.zoomLevel")

        Button {
          viewport.zoomIn()
        } label: {
          Image(systemName: "plus.magnifyingglass")
            .frame(minWidth: 32, minHeight: 32)
        }
        .disabled(!viewport.canZoomIn)
        .accessibilityLabel(words.zoomIn)
        .accessibilityIdentifier("visual.viewer.zoomIn")

        Divider()
          .frame(height: 18)

        Button(words.fit) {
          viewport.fit()
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .accessibilityIdentifier("visual.viewer.fit")

        Button(words.reset) {
          viewport.reset()
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .accessibilityIdentifier("visual.viewer.reset")
      }
      .padding(.horizontal, 16)
      .padding(.vertical, 8)
    }
    .background(Color(.systemBackground))
  }

  private func failureSymbol(for error: VisualFetchError) -> String {
    switch error {
    case .Forbidden: "lock"
    case .Behind: "arrow.down.app"
    case .Unreachable: "wifi.exclamationmark"
    case .NotFound, .TooLarge, .Failed: "exclamationmark.triangle"
    }
  }
}
