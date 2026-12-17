import CoreGraphics
import ShamanCore
import SwiftUI
import UIKit

/// One expanded published visual presented in the full still viewer.
public struct VisualViewerPresentation: Identifiable, Equatable {
  public let id = UUID()
  /// Stable ID of the inline visual card that opened the viewer, used to restore VoiceOver focus on dismissal.
  public let originID: String
  public let preview: VisualPreview
  public let stillStore: VisualStillStore

  public init(originID: String, preview: VisualPreview, stillStore: VisualStillStore) {
    self.originID = originID
    self.preview = preview
    self.stillStore = stillStore
  }

  public static func == (lhs: Self, rhs: Self) -> Bool {
    lhs.id == rhs.id && lhs.originID == rhs.originID && lhs.preview == rhs.preview
      && lhs.stillStore === rhs.stillStore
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

  public func open(originID: String, preview: VisualPreview, stillStore: VisualStillStore) {
    pendingOriginID = originID
    presented = VisualViewerPresentation(originID: originID, preview: preview, stillStore: stillStore)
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

/// Full-screen still viewer for one published visual, supporting pan, pinch/button zoom, fit/reset, landscape and
/// portrait rotation, accessible title and description, loading/failure/retry states, and clean dismissal.
public struct VisualViewerScreen: View {
  public let presentation: VisualViewerPresentation
  public let onDismiss: () -> Void

  @Environment(\.verticalSizeClass) private var verticalSizeClass
  @State private var viewport: MermaidViewport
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

  public var body: some View {
    let words = visualWords()
    let preview = presentation.preview
    let entry = presentation.stillStore.entry(for: preview.visualId)

    NavigationStack {
      VStack(spacing: 0) {
        if verticalSizeClass == .compact && hasDescriptionPanel(entry: entry) {
          HStack(spacing: 0) {
            viewerCanvas(entry: entry, words: words)
              .frame(maxWidth: .infinity, maxHeight: .infinity)
            Divider()
            descriptionPanel(entry: entry, words: words, compactLandscape: true)
              .frame(width: 240)
          }
          .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
          viewerCanvas(entry: entry, words: words)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
          if hasDescriptionPanel(entry: entry) {
            Divider()
            descriptionPanel(entry: entry, words: words, compactLandscape: false)
          }
        }

        if case .loaded = entry {
          Divider()
          controlBar(words: words)
        }
      }
      .background(Color(.systemBackground))
      .navigationBarTitleDisplayMode(.inline)
      .toolbar {
        ToolbarItem(placement: .topBarLeading) {
          Button(action: onDismiss) {
            Label(words.backToMessage, systemImage: "chevron.backward")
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
      }
      .task(id: preview.visualId) {
        presentation.stillStore.loadIfNeeded(preview.visualId)
      }
    }
    .accessibilityIdentifier("visual.viewer")
  }

  private func hasDescriptionPanel(entry: VisualStillStore.Entry) -> Bool {
    !presentation.preview.description.isEmpty
      || (presentation.preview.truncatedNote != nil && isLoaded(entry))
  }

  private func isLoaded(_ entry: VisualStillStore.Entry) -> Bool {
    if case .loaded = entry { return true }
    return false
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
    compactLandscape: Bool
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
        if let note = presentation.preview.truncatedNote, isLoaded(entry) {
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

  private func controlBar(words: VisualWords) -> some View {
    ScrollView(.horizontal, showsIndicators: false) {
      HStack(spacing: 10) {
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
