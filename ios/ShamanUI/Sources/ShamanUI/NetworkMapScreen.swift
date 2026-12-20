import ShamanCore
import SwiftUI
import UIKit

/// Per-window navigation, pan/zoom, selection, history, sensitive-detail reveal, and sheet state for the
/// phone-centred network map (Spec #1276 Phase 4, #1251, #1252, #1275, #1301, #1302).
///
/// Kept strictly in memory per window (never in `UserDefaults` or `KeptScene`), while observations are shared
/// passively from `DeviceCore.networkMap()`. Sensitive technical details are materialized only on demand and
/// released automatically whenever leaving inspection.
@Observable
@MainActor
public final class NetworkMapModel {
  public enum PresentationMode: Equatable, Sendable {
    case graph
    case list
  }

  public enum SheetLevel: Equatable, Sendable {
    case collapsed
    case half
    case expanded
  }

  public nonisolated static let phoneNodeId = "this-iphone"

  public struct Selection: Equatable, Sendable {
    public var machineId: String
    public var connectionId: String?
    public var discoveryGroupId: String?
    public var pan: CGSize
    public var zoom: CGFloat

    public init(
      machineId: String = NetworkMapModel.phoneNodeId,
      connectionId: String? = nil,
      discoveryGroupId: String? = nil,
      pan: CGSize = .zero,
      zoom: CGFloat = 1.0
    ) {
      self.machineId = machineId
      self.connectionId = connectionId
      self.discoveryGroupId = discoveryGroupId
      self.pan = pan
      self.zoom = zoom
    }
  }

  public static let minZoom: CGFloat = 0.35
  public static let maxZoom: CGFloat = 2.0

  private let device: any DeviceCore
  private let initialFocusRemote: String?
  private var appliedInitialFocus = false

  public private(set) var snapshot: NetworkMapSnapshot?
  public var selection: Selection
  public private(set) var history: [Selection] = []
  public var presentationMode: PresentationMode = .graph
  public var sheetLevel: SheetLevel
  public private(set) var revealedDetails: NetworkMapSensitiveDetails?
  public private(set) var revealedRemoteDetails: NetworkMapRemoteConnectionDetails?
  public private(set) var revealedRemoteDetailTargetId: String?
  public private(set) var isLoadingRemoteDetails = false
  public private(set) var remoteDetailError: String?
  public var showingCoverage = false
  private var inspectionToken: UInt64 = 0
  public private(set) var copiedDiagnostics = false
  public var selectedHistorySequence: UInt64?
  public private(set) var checkError: String?
  public private(set) var pendingAnnouncement: String?
  public private(set) var focusHeadingTick: Int = 0

  public init(device: any DeviceCore, focusRemote: String? = nil) {
    self.device = device
    self.initialFocusRemote = focusRemote
    self.selection = Selection(machineId: Self.phoneNodeId)
    self.sheetLevel = focusRemote == nil ? .collapsed : .half
  }

  /// Passively follows the device's shared network map observations, optionally wrapping each incoming snapshot
  /// transition in `animate` (so UI handoffs animate while respecting Reduce Motion).
  public func follow(animate: ((() -> Void) -> Void)? = nil) async {
    for await next in device.networkMap() {
      if let animate {
        animate { apply(next) }
      } else {
        apply(next)
      }
    }
  }

  /// Applies a revisioned snapshot, rejecting stale revisions and preserving selection across handoffs and
  /// replacements while purging vanished discovery groups or servers.
  public func apply(_ next: NetworkMapSnapshot) {
    if let current = snapshot, next.revision < current.revision {
      return
    }
    let previous = snapshot
    snapshot = next

    // Release revealed sensitive details on wake/refreshing so stale addresses or interfaces never linger.
    if next.freshness == .refreshing {
      hideDetails()
    }

    // Apply initial paired-server focus once the first snapshot arrives.
    if !appliedInitialFocus, let targetRemote = initialFocusRemote {
      appliedInitialFocus = true
      if let server = next.servers.first(where: {
        $0.remote == targetRemote || $0.id == targetRemote || $0.name == targetRemote
      }) {
        selection = Selection(machineId: server.id, connectionId: server.defaultConnectionId, pan: .zero, zoom: 1.0)
        sheetLevel = .half
      }
    }

    // Prune removed machines (including purged report-only machines) and withdrawn discovery groups from Back history.
    let validMachineIds = Set(
      [next.phone.id] + next.servers.map(\.id) + next.remoteMachines.map(\.id))
    let validGroupIds = Set(next.discoveryGroups.map(\.id))
    history.removeAll { entry in
      if let groupId = entry.discoveryGroupId {
        return !validGroupIds.contains(groupId)
      }
      return !validMachineIds.contains(entry.machineId)
    }

    // If a revealed remote connection detail target is no longer live/permitted (e.g. revoked or stale), purge it
    // immediately and bump inspectionToken so any in-flight late reply is rejected.
    if let activeTarget = revealedRemoteDetailTargetId, !next.liveRemoteDetailTargetIds.contains(activeTarget) {
      clearRemoteDetails()
    }

    // If a selected discovery group was withdrawn (e.g. denial or wake), return cleanly to this iPhone.
    if let groupId = selection.discoveryGroupId {
      if !validGroupIds.contains(groupId) {
        hideDetails()
        selection = Selection(machineId: next.phone.id)
        sheetLevel = .half
        focusHeadingTick &+= 1
        pendingAnnouncement = next.words.selectionRemovedAnnouncement
      }
      return
    }

    // Preserve selection if the machine is still present; otherwise return to this iPhone.
    if !validMachineIds.contains(selection.machineId) {
      hideDetails()
      selection = Selection(machineId: next.phone.id)
      sheetLevel = .half
      focusHeadingTick &+= 1
      pendingAnnouncement = next.words.selectionRemovedAnnouncement
      return
    }

    if let server = next.servers.first(where: { $0.id == selection.machineId }) {
      if let selectedConnId = selection.connectionId {
        if let updatedConn = server.connections.first(where: { $0.id == selectedConnId }) {
          // Keep A selected through handoff promotion and even when A ends.
          if previous != nil, let announcement = updatedConn.accessibilityAnnouncement {
            pendingAnnouncement = announcement
          }
        } else {
          selection.connectionId = server.defaultConnectionId
        }
      } else {
        selection.connectionId = server.defaultConnectionId
      }
    } else {
      selection.connectionId = nil
    }
  }

  public func consumeAnnouncement() -> String? {
    defer { pendingAnnouncement = nil }
    return pendingAnnouncement
  }

  public var selectedDiscoveryGroup: NetworkMapDiscoveryGroup? {
    guard let groupId = selection.discoveryGroupId else { return nil }
    return snapshot?.discoveryGroups.first(where: { $0.id == groupId })
  }

  public var selectedServer: NetworkMapServer? {
    guard selection.discoveryGroupId == nil else { return nil }
    return snapshot?.servers.first(where: { $0.id == selection.machineId })
  }

  public var selectedRemoteMachine: NetworkMapRemoteMachine? {
    guard selection.discoveryGroupId == nil else { return nil }
    return snapshot?.remoteMachines.first(where: { $0.id == selection.machineId })
  }

  public var selectedConnection: NetworkMapConnection? {
    guard let server = selectedServer else { return nil }
    if let connId = selection.connectionId, let match = server.connections.first(where: { $0.id == connId }) {
      return match
    }
    if let defaultId = server.defaultConnectionId {
      return server.connections.first(where: { $0.id == defaultId })
    }
    return nil
  }

  public var canGoBack: Bool {
    !history.isEmpty
  }

  public var inspectorTitle: String {
    guard let snapshot else { return networkMapWords().title }
    if showingCoverage {
      return snapshot.words.coverageHeading
    }
    if let group = selectedDiscoveryGroup {
      return group.title
    }
    if let conn = selectedConnection {
      return conn.inspectorTitle
    }
    if let server = selectedServer {
      return server.name
    }
    if let remoteMachine = selectedRemoteMachine {
      return remoteMachine.name
    }
    return snapshot.phone.name
  }

  private func resetInspection() {
    hideDetails()
    showingCoverage = false
    copiedDiagnostics = false
    selectedHistorySequence = nil
    checkError = nil
  }

  public func openCoverage() {
    hideDetails()
    showingCoverage = true
    if sheetLevel == .collapsed {
      sheetLevel = .half
    }
    focusHeadingTick &+= 1
  }

  public func closeCoverage() {
    showingCoverage = false
    focusHeadingTick &+= 1
  }

  public func selectMachine(_ machineId: String, connectionId: String? = nil) {
    let sameMachine = selection.discoveryGroupId == nil && machineId == selection.machineId
    let resolvedConnection: String?
    if let connectionId {
      resolvedConnection = connectionId
    } else if let server = snapshot?.servers.first(where: { $0.id == machineId }) {
      if sameMachine, let existing = selection.connectionId, server.connections.contains(where: { $0.id == existing }) {
        resolvedConnection = existing
      } else {
        resolvedConnection = server.defaultConnectionId
      }
    } else {
      resolvedConnection = nil
    }

    let changed = !sameMachine || resolvedConnection != selection.connectionId
    if changed {
      resetInspection()
      history.append(selection)
    }
    if !sameMachine {
      selection = Selection(
        machineId: machineId, connectionId: resolvedConnection, discoveryGroupId: nil, pan: .zero, zoom: selection.zoom)
      focusHeadingTick &+= 1
    } else if resolvedConnection != selection.connectionId {
      selection.connectionId = resolvedConnection
    } else {
      selection.pan = .zero
    }
    if sheetLevel == .collapsed || !sameMachine {
      sheetLevel = .half
    }
  }

  public func selectDiscoveryGroup(_ groupId: String) {
    guard selection.discoveryGroupId != groupId else {
      if sheetLevel == .collapsed {
        sheetLevel = .half
      }
      return
    }
    resetInspection()
    history.append(selection)
    selection = Selection(
      machineId: snapshot?.phone.id ?? Self.phoneNodeId,
      connectionId: nil,
      discoveryGroupId: groupId,
      pan: .zero,
      zoom: selection.zoom)
    focusHeadingTick &+= 1
    sheetLevel = .half
  }

  public func goBack() {
    guard let previous = history.popLast() else { return }
    resetInspection()
    selection = previous
    focusHeadingTick &+= 1
  }

  public func centreOnThisIPhone() {
    let phoneId = snapshot?.phone.id ?? Self.phoneNodeId
    resetInspection()
    if selection.discoveryGroupId != nil || selection.machineId != phoneId || selection.pan != .zero
      || selection.zoom != 1.0
    {
      if selection.discoveryGroupId != nil || selection.machineId != phoneId {
        history.append(selection)
      }
      selection = Selection(machineId: phoneId, connectionId: nil, discoveryGroupId: nil, pan: .zero, zoom: 1.0)
      focusHeadingTick &+= 1
    }
    sheetLevel = .collapsed
  }

  public func togglePresentationMode() {
    presentationMode = presentationMode == .graph ? .list : .graph
  }

  public func zoomIn() {
    selection.zoom = min(Self.maxZoom, selection.zoom * 1.2)
  }

  public func zoomOut() {
    selection.zoom = max(Self.minZoom, selection.zoom / 1.2)
  }

  public func applyPan(_ delta: CGSize) {
    selection.pan.width += delta.width
    selection.pan.height += delta.height
  }

  public func applyZoom(_ magnification: CGFloat) {
    selection.zoom = min(Self.maxZoom, max(Self.minZoom, selection.zoom * magnification))
  }

  public func lowerSheet() {
    switch sheetLevel {
    case .expanded:
      hideDetails()
      sheetLevel = .half
    case .half, .collapsed:
      hideDetails()
      sheetLevel = .collapsed
    }
  }

  public func raiseSheet() {
    switch sheetLevel {
    case .collapsed: sheetLevel = .half
    case .half, .expanded: sheetLevel = .expanded
    }
  }

  /// Materializes permitted sensitive technical details strictly on demand for the currently selected server or
  /// Bonjour discovery group.
  public func revealDetails() {
    let targetId = selectedDiscoveryGroup?.id ?? selectedServer?.id
    guard let targetId else { return }
    revealedDetails = device.networkMapSensitiveDetails(targetId)
  }

  /// Immediately hides and releases any revealed local or remote technical details and invalidates in-flight reveals.
  public func hideDetails() {
    revealedDetails = nil
    clearRemoteDetails()
  }

  private func clearRemoteDetails() {
    inspectionToken &+= 1
    revealedRemoteDetails = nil
    revealedRemoteDetailTargetId = nil
    isLoadingRemoteDetails = false
    remoteDetailError = nil
  }

  /// Reveals scoped remote connection details strictly on explicit request during inspection, rejecting late replies
  /// if revoked, superseded, stale, or after leaving inspection.
  public func revealRemoteDetails(targetId: String) async {
    if revealedRemoteDetailTargetId == targetId && (revealedRemoteDetails != nil || isLoadingRemoteDetails) {
      clearRemoteDetails()
      return
    }
    clearRemoteDetails()
    let token = inspectionToken
    revealedRemoteDetailTargetId = targetId
    isLoadingRemoteDetails = true

    let details = await device.networkMapRemoteConnectionDetails(targetId)

    // Reject late reply if inspection changed, details were dismissed, or target disappeared while in flight.
    guard token == inspectionToken, let current = snapshot,
      current.liveRemoteDetailTargetIds.contains(targetId)
    else {
      return
    }
    isLoadingRemoteDetails = false
    if details.status == .loaded {
      revealedRemoteDetails = details
      remoteDetailError = nil
    } else {
      revealedRemoteDetails = nil
      revealedRemoteDetailTargetId = nil
      remoteDetailError = details.statusNote
    }
  }

  public func toggleDetails() {
    if revealedDetails != nil {
      hideDetails()
    } else {
      revealDetails()
    }
  }

  /// Builds the redacted diagnostic copy for the currently selected server, report-only machine, or connection
  /// (strictly allowlisted, even when sensitive details are revealed).
  @discardableResult
  public func copyDiagnostics() -> String {
    let machineId = selectedServer?.id ?? selectedRemoteMachine?.id ?? (snapshot?.phone.id ?? Self.phoneNodeId)
    let text = device.networkMapRedactedDiagnostics(
      machineId: machineId, connectionId: selectedConnection?.id)
    copiedDiagnostics = true
    return text
  }

  public func toggleHistoryEvent(_ sequence: UInt64) {
    selectedHistorySequence = selectedHistorySequence == sequence ? nil : sequence
  }

  /// Runs an explicit bounded connectivity check strictly for an eligible outgoing pairing on this phone.
  public func checkConnectivity(_ server: NetworkMapServer) async {
    guard server.canCheckConnectivity else { return }
    checkError = nil
    do {
      try await device.checkConnectivity(server.remote)
    } catch {
      checkError = error.message
    }
  }
}

/// Pure graph layout and Bonjour region geometry helpers so discovery regions never enclose non-member machines or
/// this iPhone (`#1275`, `#1302`).
public enum NetworkMapLayout {
  private static let nodeObstacleSize = CGSize(width: 124, height: 68)

  public static func serverPosition(index: Int, total: Int) -> CGPoint {
    switch (total, index) {
    case (1, 0): return CGPoint(x: 0, y: 155)
    case (2, 0): return CGPoint(x: -90, y: 150)
    case (2, 1): return CGPoint(x: 90, y: 150)
    case (3, 0): return CGPoint(x: -90, y: 155)
    case (3, 1): return CGPoint(x: 90, y: 155)
    case (3, 2): return CGPoint(x: 0, y: -145)
    case (4, 0): return CGPoint(x: -88, y: 155)
    case (4, 1): return CGPoint(x: 88, y: 155)
    case (4, 2): return CGPoint(x: -88, y: -145)
    case (4, 3): return CGPoint(x: 88, y: -145)
    default:
      let angle = (Double(index) / Double(max(total, 1))) * (2.0 * .pi) + (.pi / 2.0)
      let radius: CGFloat = max(175, CGFloat(total) * 30)
      return CGPoint(x: cos(angle) * radius, y: sin(angle) * radius)
    }
  }

  public static func remoteMachinePosition(index: Int, total: Int, serverCount: Int = 4) -> CGPoint {
    let count = max(total, 1)
    let angle = (Double(index) / Double(count)) * (2.0 * .pi) + (.pi / 4.0)
    let innerRadius: CGFloat = serverCount > 4 ? max(175, CGFloat(serverCount) * 30) : 175
    let radius: CGFloat = max(285, innerRadius + 125, CGFloat(total) * 34)
    return CGPoint(x: cos(angle) * radius, y: sin(angle) * radius)
  }

  public static func canvasDimension(for snapshot: NetworkMapSnapshot) -> CGFloat {
    let innerRadius: CGFloat = snapshot.servers.count > 4 ? max(175, CGFloat(snapshot.servers.count) * 30) : 175
    let outerRadius: CGFloat =
      snapshot.remoteMachines.isEmpty
      ? innerRadius
      : max(285, innerRadius + 125, CGFloat(snapshot.remoteMachines.count) * 34)
    return max(1000, (outerRadius + 180) * 2)
  }

  public static func point(for machineId: String, in snapshot: NetworkMapSnapshot) -> CGPoint {
    if machineId == snapshot.phone.id { return .zero }
    if let index = snapshot.servers.firstIndex(where: { $0.id == machineId }) {
      return serverPosition(index: index, total: snapshot.servers.count)
    }
    if let index = snapshot.remoteMachines.firstIndex(where: { $0.id == machineId }) {
      return remoteMachinePosition(
        index: index, total: snapshot.remoteMachines.count, serverCount: snapshot.servers.count)
    }
    return .zero
  }

  /// Computes one or more disjoint region rects covering `group.memberIds` without ever enclosing `This iPhone`
  /// at `(0, 0)` or any non-member server. Contiguous same-group members merge into one shared region; members
  /// separated by the phone or non-members stay in separate member/cluster regions.
  public static func regionRects(for group: NetworkMapDiscoveryGroup, in snapshot: NetworkMapSnapshot) -> [CGRect] {
    let memberSet = Set(group.memberIds)
    let memberPoints: [CGPoint] = snapshot.servers.enumerated().compactMap { index, server in
      guard memberSet.contains(server.id) else { return nil }
      return serverPosition(index: index, total: snapshot.servers.count)
    }
    guard !memberPoints.isEmpty else { return [] }

    // Non-member obstacles: This iPhone at (0, 0) plus every server not in this Bonjour group.
    var obstacles: [CGRect] = [
      CGRect(
        x: -nodeObstacleSize.width / 2,
        y: -nodeObstacleSize.height / 2,
        width: nodeObstacleSize.width,
        height: nodeObstacleSize.height)
    ]
    for (index, server) in snapshot.servers.enumerated() where !memberSet.contains(server.id) {
      let pt = serverPosition(index: index, total: snapshot.servers.count)
      obstacles.append(
        CGRect(
          x: pt.x - nodeObstacleSize.width / 2,
          y: pt.y - nodeObstacleSize.height / 2,
          width: nodeObstacleSize.width,
          height: nodeObstacleSize.height))
    }

    var rects: [CGRect] = memberPoints.map { pt in
      CGRect(x: pt.x - 72, y: pt.y - 56, width: 144, height: 104)
    }

    var mergedAny = true
    while mergedAny && rects.count > 1 {
      mergedAny = false
      outer: for i in 0..<rects.count {
        for j in (i + 1)..<rects.count {
          let candidate = rects[i].union(rects[j])
          if !obstacles.contains(where: { candidate.intersects($0) }) {
            rects[i] = candidate
            rects.remove(at: j)
            mergedAny = true
            break outer
          }
        }
      }
    }
    return rects
  }
}

/// Native phone-centred network map with interactive graph, labelled Bonjour interface regions, equivalent
/// accessible list, and 3-detent bottom sheet with connection cards, measurements, history, on-demand sensitive
/// details, and redacted diagnostics copy (Spec #1276 Phase 4, #1251, #1252, #1275, #1301, #1302).
public struct NetworkMapScreen: View {
  private static let collapsedDetent = PresentationDetent.height(165)

  @Environment(\.dismiss) private var dismiss
  @Environment(\.openURL) private var openURL
  @Environment(\.scenePhase) private var scenePhase
  @Environment(\.accessibilityReduceMotion) private var reduceMotion
  @Environment(\.dynamicTypeSize) private var dynamicTypeSize
  @State private var model: NetworkMapModel
  @State private var sheetPresented = true
  @State private var sheetHeight: CGFloat = 180
  @GestureState private var dragTranslation: CGSize = .zero
  @GestureState private var pinchScale: CGFloat = 1.0
  @AccessibilityFocusState private var headingFocused: Bool

  public init(device: any DeviceCore, focusRemote: String? = nil) {
    _model = State(initialValue: NetworkMapModel(device: device, focusRemote: focusRemote))
  }

  public static func transitionAnimation(reduceMotion: Bool) -> Animation? {
    reduceMotion ? nil : .easeInOut(duration: 0.25)
  }

  private var motion: Animation? {
    Self.transitionAnimation(reduceMotion: reduceMotion)
  }

  private var activeCollapsedDetent: PresentationDetent {
    dynamicTypeSize.isAccessibilitySize ? .height(215) : Self.collapsedDetent
  }

  private var detentBinding: Binding<PresentationDetent> {
    Binding(
      get: {
        switch model.sheetLevel {
        case .collapsed: activeCollapsedDetent
        case .half: .medium
        case .expanded: .large
        }
      },
      set: { newValue in
        if newValue == .large {
          model.sheetLevel = .expanded
        } else if newValue == .medium {
          model.hideDetails()
          model.sheetLevel = .half
        } else {
          model.hideDetails()
          model.sheetLevel = .collapsed
        }
      })
  }

  public var body: some View {
    GeometryReader { bounds in
      VStack(spacing: 0) {
        header
        if let failure = model.checkError ?? model.remoteDetailError {
          Banner(text: failure)
            .accessibilityIdentifier("map.errorBanner")
        }
        if let snapshot = model.snapshot {
          if let banner = snapshot.discoveryBanner, model.presentationMode == .graph {
            denialBanner(banner)
              .padding(.horizontal, 12)
              .padding(.bottom, 6)
          }
          if model.presentationMode == .list {
            machineList(snapshot)
          } else {
            graph(snapshot)
          }
        } else {
          ProgressView()
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
      }
      .padding(.bottom, max(0, min(bounds.size.height - 115, sheetHeight - bounds.safeAreaInsets.bottom)))
    }
    .background(Color(uiColor: .systemGroupedBackground))
    .task {
      await model.follow { update in
        withAnimation(motion, update)
      }
    }
    .onDisappear {
      model.hideDetails()
    }
    .onChange(of: scenePhase) { _, phase in
      if phase != .active {
        model.hideDetails()
      }
    }
    .onChange(of: model.sheetLevel) { _, level in
      if level != .expanded {
        model.hideDetails()
      }
    }
    .onChange(of: model.focusHeadingTick) {
      headingFocused = true
    }
    .onChange(of: model.pendingAnnouncement) {
      if let message = model.consumeAnnouncement() {
        AccessibilityNotification.Announcement(message).post()
      }
    }
    .sheet(isPresented: $sheetPresented) {
      inspector
        .onGeometryChange(for: CGFloat.self) { proxy in
          proxy.size.height + proxy.safeAreaInsets.bottom
        } action: { height in
          if model.sheetLevel != .expanded {
            sheetHeight = height
          }
        }
        .presentationDetents([activeCollapsedDetent, .medium, .large], selection: detentBinding)
        .presentationDragIndicator(.visible)
        .presentationBackgroundInteraction(.enabled(upThrough: .medium))
        .interactiveDismissDisabled()
    }
  }

  // MARK: Header & Denial Banner

  private var header: some View {
    let words = model.snapshot?.words ?? networkMapWords()
    return VStack(spacing: 0) {
      HStack {
        Button("Close", systemImage: "xmark") {
          model.hideDetails()
          dismiss()
        }
        .labelStyle(.iconOnly)
        .frame(width: 44, height: 44)
        .accessibilityIdentifier("map.close")
        Spacer()
        Text(verbatim: words.title)
          .font(.headline)
          .accessibilityAddTraits(.isHeader)
          .accessibilityIdentifier("map.header")
        Spacer()
        Button(
          model.presentationMode == .list ? words.graphModeLabel : words.listModeLabel,
          systemImage: model.presentationMode == .list ? "map" : "list.bullet"
        ) {
          withAnimation(motion) {
            model.togglePresentationMode()
          }
        }
        .labelStyle(.iconOnly)
        .frame(width: 44, height: 44)
        .accessibilityIdentifier("map.list")
      }
      HStack {
        Button(words.backLabel, systemImage: "chevron.backward") {
          withAnimation(motion) {
            model.goBack()
          }
        }
        .disabled(!model.canGoBack)
        .accessibilityIdentifier("map.back")
        Spacer()
        HStack(spacing: 8) {
          if let banner = model.snapshot?.freshnessBanner {
            Label(banner, systemImage: "clock")
              .font(.caption)
              .foregroundStyle(.secondary)
              .lineLimit(1)
              .accessibilityIdentifier("map.freshness")
          }
          if let snapshot = model.snapshot, !snapshot.coverage.isEmpty {
            Button {
              withAnimation(motion) {
                model.openCoverage()
              }
            } label: {
              Label(snapshot.coverageSummary, systemImage: "antenna.radiowaves.left.and.right")
                .font(.caption.weight(.medium))
                .lineLimit(1)
            }
            .buttonStyle(.bordered)
            .controlSize(.mini)
            .labelStyle(.titleAndIcon)
            .accessibilityIdentifier("map.coverage")
          }
        }
        Spacer()
        Button(words.centreOnIphoneLabel, systemImage: "location.viewfinder") {
          withAnimation(motion) {
            model.centreOnThisIPhone()
          }
        }
        .accessibilityIdentifier("map.centre")
      }
      .font(.subheadline)
      .labelStyle(.iconOnly)
      .frame(minHeight: 44)
      .padding(.horizontal, 12)
    }
    .padding(.horizontal, 8)
    .dynamicTypeSize(...DynamicTypeSize.xxxLarge)
  }

  private func denialBanner(_ banner: NetworkMapDiscoveryBanner) -> some View {
    VStack(alignment: .leading, spacing: 6) {
      HStack(alignment: .top, spacing: 8) {
        Image(systemName: "wifi.exclamationmark")
          .foregroundStyle(.orange)
        VStack(alignment: .leading, spacing: 2) {
          Text(verbatim: banner.title)
            .font(.subheadline.bold())
          Text(verbatim: banner.message)
            .font(.footnote)
            .foregroundStyle(.secondary)
        }
      }
      Button(banner.settingsLabel) {
        if let url = URL(string: UIApplication.openSettingsURLString) {
          openURL(url)
        }
      }
      .font(.footnote.weight(.semibold))
      .buttonStyle(.bordered)
      .controlSize(.small)
      .accessibilityIdentifier("map.discovery.openSettings")
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(10)
    .background(.orange.opacity(0.12), in: .rect(cornerRadius: 12))
    .accessibilityElement(children: .contain)
    .accessibilityLabel(banner.accessibilityLabel)
    .accessibilityIdentifier("map.discovery.denied")
  }

  // MARK: Accessible list

  private func machineList(_ snapshot: NetworkMapSnapshot) -> some View {
    ScrollViewReader { proxy in
      List {
        if let banner = snapshot.discoveryBanner {
          Section {
            denialBanner(banner)
              .listRowInsets(EdgeInsets(top: 6, leading: 12, bottom: 6, trailing: 12))
          }
        }

        Button {
          model.selectMachine(snapshot.phone.id)
        } label: {
          HStack {
            VStack(alignment: .leading, spacing: 3) {
              Text(verbatim: snapshot.phone.name).font(.headline)
              Text(verbatim: snapshot.phone.summary).font(.subheadline).foregroundStyle(.secondary)
            }
            Spacer()
            if model.selection.discoveryGroupId == nil && model.selection.machineId == snapshot.phone.id {
              Image(systemName: "checkmark").foregroundStyle(Color.accentColor)
            }
          }
          .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .id(snapshot.phone.id)
        .accessibilityLabel(snapshot.phone.accessibilityLabel)
        .accessibilityAddTraits(
          model.selection.discoveryGroupId == nil && model.selection.machineId == snapshot.phone.id ? .isSelected : []
        )
        .accessibilityIdentifier("map.list.phone")

        Section(snapshot.words.pairedServersHeading) {
          if snapshot.servers.isEmpty {
            Text(verbatim: snapshot.words.emptyServersMessage)
              .foregroundStyle(.secondary)
              .accessibilityIdentifier("map.list.empty")
          } else {
            ForEach(snapshot.servers, id: \.id) { server in
              let serverSelected = model.selection.discoveryGroupId == nil && model.selection.machineId == server.id
              Button {
                model.selectMachine(server.id)
              } label: {
                HStack {
                  VStack(alignment: .leading, spacing: 3) {
                    Text(verbatim: server.name).font(.headline)
                    Text(verbatim: server.collapsedSummary).font(.subheadline).foregroundStyle(.secondary)
                    if server.accessPaused {
                      Text(verbatim: server.accessLabel).font(.caption).foregroundStyle(.orange)
                    }
                  }
                  Spacer()
                  if serverSelected {
                    Image(systemName: "checkmark").foregroundStyle(Color.accentColor)
                  }
                }
                .contentShape(Rectangle())
              }
              .buttonStyle(.plain)
              .id(server.id)
              .accessibilityLabel(server.accessibilityLabel)
              .accessibilityAddTraits(serverSelected ? .isSelected : [])
              .accessibilityIdentifier("map.list.server.\(server.name)")

              ForEach(server.connections, id: \.id) { conn in
                let connSelected = serverSelected && model.selection.connectionId == conn.id
                Button {
                  model.selectMachine(server.id, connectionId: conn.id)
                } label: {
                  HStack(spacing: 8) {
                    Text(verbatim: conn.badge)
                      .font(.caption.bold())
                      .frame(width: 24, height: 22)
                      .foregroundStyle(connSelected ? Color.white : Color.primary)
                      .background(
                        connSelected ? Color.indigo : Color.secondary.opacity(0.14),
                        in: .rect(cornerRadius: 6))
                    VStack(alignment: .leading, spacing: 2) {
                      HStack(spacing: 6) {
                        Text(verbatim: conn.routeLabel).font(.subheadline.weight(.medium))
                        if let latency = conn.latencyBadge {
                          Text(verbatim: latency)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        }
                      }
                      Text(verbatim: conn.backupLabel).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    if connSelected {
                      Image(systemName: "checkmark").foregroundStyle(Color.accentColor)
                    }
                  }
                  .padding(.leading, 16)
                  .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel(conn.accessibilityLabel)
                .accessibilityAddTraits(connSelected ? .isSelected : [])
                .accessibilityIdentifier("map.list.conn.\(server.name).\(conn.badge)")
              }
            }
          }
        }

        if !snapshot.coverage.isEmpty {
          Section(snapshot.words.coverageHeading) {
            Button {
              model.openCoverage()
            } label: {
              HStack {
                VStack(alignment: .leading, spacing: 2) {
                  Text(verbatim: snapshot.coverageSummary).font(.subheadline.weight(.medium))
                  Text(verbatim: snapshot.coverageNote).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Image(systemName: "chevron.forward").font(.footnote).foregroundStyle(.secondary)
              }
              .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("map.list.coverage")
          }
        }

        // Matching Bonjour interface sections in List mode (#1275, #1302).
        ForEach(snapshot.discoveryGroups, id: \.id) { group in
          let groupSelected = model.selection.discoveryGroupId == group.id
          Section(group.badge) {
            Button {
              model.selectDiscoveryGroup(group.id)
            } label: {
              HStack {
                VStack(alignment: .leading, spacing: 2) {
                  Text(verbatim: group.observerLabel).font(.subheadline.weight(.medium))
                  Text(verbatim: group.ageLabel).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                if groupSelected {
                  Image(systemName: "checkmark").foregroundStyle(Color.accentColor)
                }
              }
              .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .id(group.id)
            .accessibilityLabel(group.accessibilityLabel)
            .accessibilityAddTraits(groupSelected ? .isSelected : [])
            .accessibilityIdentifier("map.list.group.\(group.id)")

            ForEach(group.members, id: \.serverId) { member in
              Button {
                model.selectMachine(member.serverId)
              } label: {
                VStack(alignment: .leading, spacing: 2) {
                  HStack {
                    Text(verbatim: member.serverName).font(.subheadline)
                    Spacer()
                    Text(verbatim: member.ageLabel).font(.caption).foregroundStyle(.secondary)
                  }
                  if let pathNote = member.pathNote {
                    Text(verbatim: pathNote)
                      .font(.caption)
                      .foregroundStyle(member.usesRelay ? .orange : .secondary)
                  }
                }
                .contentShape(Rectangle())
              }
              .buttonStyle(.plain)
              .accessibilityLabel(member.accessibilityLabel)
              .accessibilityIdentifier("map.list.group.\(group.id).\(member.serverId)")
            }
          }
        }

        if !snapshot.remoteMachines.isEmpty {
          Section(snapshot.words.discoveredMachinesHeading) {
            ForEach(snapshot.remoteMachines, id: \.id) { machine in
              let selected = model.selection.discoveryGroupId == nil && model.selection.machineId == machine.id
              Button {
                model.selectMachine(machine.id)
              } label: {
                HStack {
                  VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                      Text(verbatim: machine.name).font(.headline)
                      Text(verbatim: machine.badge)
                        .font(.caption2.weight(.semibold))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.secondary.opacity(0.16), in: Capsule())
                    }
                    Text(verbatim: machine.collapsedSummary).font(.subheadline).foregroundStyle(.secondary)
                  }
                  Spacer()
                  if selected {
                    Image(systemName: "checkmark").foregroundStyle(Color.accentColor)
                  }
                }
                .contentShape(Rectangle())
              }
              .buttonStyle(.plain)
              .id(machine.id)
              .accessibilityLabel(machine.accessibilityLabel)
              .accessibilityAddTraits(selected ? .isSelected : [])
              .accessibilityIdentifier("map.list.remote.\(machine.name)")
            }
          }
        }

        if !snapshot.remoteRelationships.isEmpty {
          Section(snapshot.words.reportedConnectionsHeading) {
            ForEach(snapshot.remoteRelationships, id: \.id) { rel in
              Button {
                model.selectMachine(rel.targetId)
              } label: {
                VStack(alignment: .leading, spacing: 3) {
                  HStack {
                    Text(verbatim: rel.directionLabel).font(.subheadline.weight(.medium))
                    Spacer()
                    Text(verbatim: rel.edgeLabel)
                      .font(.caption.weight(.semibold))
                      .foregroundStyle(rel.hasDisagreement ? Color.orange : Color.secondary)
                  }
                  if let disagreement = rel.disagreementSummary {
                    Text(verbatim: disagreement).font(.caption).foregroundStyle(.orange)
                  } else if let stale = rel.staleNote {
                    Text(verbatim: stale).font(.caption).foregroundStyle(.secondary)
                  } else if let reporter = rel.reporters.first {
                    Text(verbatim: reporter).font(.caption).foregroundStyle(.secondary)
                  }
                }
                .contentShape(Rectangle())
              }
              .buttonStyle(.plain)
              .accessibilityLabel(rel.accessibilityLabel)
              .accessibilityIdentifier("map.list.rel.\(rel.sourceName).\(rel.targetName)")
            }
          }
        }
      }
      .listStyle(.plain)
      .accessibilityIdentifier("map.list.view")
      .onAppear { proxy.scrollTo(model.selection.discoveryGroupId ?? model.selection.machineId, anchor: .center) }
      .onChange(of: model.selection.machineId) {
        proxy.scrollTo(model.selection.discoveryGroupId ?? model.selection.machineId, anchor: .center)
      }
      .onChange(of: model.selection.discoveryGroupId) {
        proxy.scrollTo(model.selection.discoveryGroupId ?? model.selection.machineId, anchor: .center)
      }
    }
  }

  // MARK: Phone-centred graph

  private var activeScale: CGFloat {
    min(NetworkMapModel.maxZoom, max(NetworkMapModel.minZoom, model.selection.zoom * pinchScale))
  }

  private func graph(_ snapshot: NetworkMapSnapshot) -> some View {
    GeometryReader { proxy in
      let canvasSize = NetworkMapLayout.canvasDimension(for: snapshot)
      let center: CGFloat = canvasSize / 2
      let isPinching = abs(pinchScale - 1.0) > 0.02
      let focus: CGPoint = {
        if let group = model.selectedDiscoveryGroup,
          let rect = NetworkMapLayout.regionRects(for: group, in: snapshot).first
        {
          return CGPoint(x: rect.midX, y: rect.midY)
        }
        return NetworkMapLayout.point(for: model.selection.machineId, in: snapshot)
      }()
      let effectiveDrag = isPinching ? .zero : dragTranslation
      let origin = CGPoint(
        x: proxy.size.width / 2 + model.selection.pan.width + effectiveDrag.width - focus.x * activeScale,
        y: proxy.size.height / 2 + model.selection.pan.height + effectiveDrag.height - focus.y * activeScale)

      ZStack(alignment: .topLeading) {
        // Subtle dot grid background.
        Canvas { context, size in
          for x in stride(from: 8.0, to: size.width, by: 18) {
            for y in stride(from: 8.0, to: size.height, by: 18) {
              context.fill(
                Path(ellipseIn: CGRect(x: x, y: y, width: 1.7, height: 1.7)),
                with: .color(.secondary.opacity(0.24)))
            }
          }
        }
        .accessibilityHidden(true)

        ZStack(alignment: .topLeading) {
          // Labelled Bonjour receiving-interface regions (#1275, #1302).
          ForEach(snapshot.discoveryGroups, id: \.id) { group in
            let rects = NetworkMapLayout.regionRects(for: group, in: snapshot)
            let selected = model.selection.discoveryGroupId == group.id
            ForEach(Array(rects.enumerated()), id: \.offset) { idx, rect in
              RoundedRectangle(cornerRadius: 22)
                .fill(selected ? Color.teal.opacity(0.14) : Color.teal.opacity(0.07))
                .overlay {
                  RoundedRectangle(cornerRadius: 22)
                    .stroke(
                      selected ? Color.teal : Color.teal.opacity(0.45),
                      style: StrokeStyle(lineWidth: selected ? 2 : 1.5, dash: [6, 4]))
                }
                .frame(width: rect.width, height: rect.height)
                .position(x: center + rect.midX, y: center + rect.midY)
                .allowsHitTesting(false)
                .accessibilityHidden(true)

              if idx == 0 {
                Button {
                  withAnimation(motion) {
                    model.selectDiscoveryGroup(group.id)
                  }
                } label: {
                  Label(group.badge, systemImage: "bonjour")
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 5)
                    .foregroundStyle(selected ? Color.white : Color.teal)
                    .background(
                      selected ? Color.teal : Color(uiColor: .secondarySystemGroupedBackground),
                      in: Capsule()
                    )
                    .overlay {
                      Capsule().stroke(Color.teal.opacity(0.6), lineWidth: 1)
                    }
                }
                .buttonStyle(.plain)
                .fixedSize()
                .accessibilityLabel(group.accessibilityLabel)
                .accessibilityAddTraits(selected ? .isSelected : [])
                .accessibilityIdentifier("map.region.\(group.id)")
                .position(x: center + rect.midX, y: center + rect.minY + 12)
              }
            }
          }

          wires(snapshot, center: center)

          // Tappable connection wire pills for live and retained ended connections.
          ForEach(Array(snapshot.servers.enumerated()), id: \.element.id) { serverIndex, server in
            let target = NetworkMapLayout.serverPosition(index: serverIndex, total: snapshot.servers.count)
            ForEach(Array(server.connections.enumerated()), id: \.element.id) { connIndex, conn in
              let pillPoint = wireMidpoint(
                from: .zero, to: target, laneIndex: connIndex, laneCount: server.connections.count)
              let isSelected =
                model.selection.discoveryGroupId == nil && model.selection.machineId == server.id
                && model.selection.connectionId == conn.id
              Button {
                withAnimation(motion) {
                  model.selectMachine(server.id, connectionId: conn.id)
                }
              } label: {
                VStack(spacing: 2) {
                  Text(verbatim: conn.wireTitle).font(.caption.bold())
                  Text(verbatim: conn.wireSubtitle).font(.caption2).foregroundStyle(.secondary)
                }
                .foregroundStyle(conn.edgeMuted && !isSelected ? .secondary : .primary)
                .padding(.horizontal, 9)
                .padding(.vertical, 6)
                .background(.background, in: .rect(cornerRadius: 12))
                .overlay {
                  RoundedRectangle(cornerRadius: 12)
                    .stroke(
                      isSelected ? Color.accentColor : .secondary.opacity(conn.edgeMuted ? 0.35 : 0.55),
                      style: StrokeStyle(
                        lineWidth: isSelected ? 2 : 1.5,
                        dash: conn.edgeDashed ? [4, 3] : []))
                }
              }
              .buttonStyle(.plain)
              .fixedSize()
              .accessibilityLabel(conn.accessibilityLabel)
              .accessibilityAddTraits(isSelected ? .isSelected : [])
              .accessibilityIdentifier("map.wire.\(server.name).\(conn.badge)")
              .position(x: center + pillPoint.x, y: center + pillPoint.y)
            }
          }

          // Central "This iPhone" node.
          machineNode(
            id: snapshot.phone.id,
            title: snapshot.phone.name,
            detail: snapshot.phone.nodeDetail,
            symbol: "iphone",
            accessibilityLabel: snapshot.phone.accessibilityLabel,
            identifier: "map.node.phone"
          )
          .position(x: center, y: center)

          // Paired outgoing server nodes.
          ForEach(Array(snapshot.servers.enumerated()), id: \.element.id) { index, server in
            let pos = NetworkMapLayout.serverPosition(index: index, total: snapshot.servers.count)
            machineNode(
              id: server.id,
              title: server.name,
              detail: server.nodeDetail,
              symbol: server.symbolName,
              accessibilityLabel: server.accessibilityLabel,
              identifier: "map.node.\(server.name)"
            )
            .position(x: center + pos.x, y: center + pos.y)
          }

          // Tappable pills for reported remote relationships.
          ForEach(snapshot.remoteRelationships, id: \.id) { rel in
            let start = NetworkMapLayout.point(for: rel.sourceId, in: snapshot)
            let end = NetworkMapLayout.point(for: rel.targetId, in: snapshot)
            let mid = CGPoint(x: (start.x + end.x) * 0.5, y: (start.y + end.y) * 0.5)
            Button {
              withAnimation(motion) {
                model.selectMachine(rel.targetId)
              }
            } label: {
              Text(verbatim: rel.edgeLabel)
                .font(.caption2.weight(.semibold))
                .foregroundStyle(
                  rel.hasDisagreement ? Color.orange : (rel.edgeMuted ? Color.secondary : Color.primary)
                )
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                .background(.background, in: Capsule())
                .overlay {
                  Capsule().stroke(
                    rel.hasDisagreement ? Color.orange : Color.secondary.opacity(0.45),
                    style: StrokeStyle(lineWidth: 1.2, dash: rel.edgeDashed ? [4, 3] : []))
                }
            }
            .buttonStyle(.plain)
            .fixedSize()
            .accessibilityLabel(rel.accessibilityLabel)
            .accessibilityIdentifier("map.remoteWire.\(rel.sourceName).\(rel.targetName)")
            .position(x: center + mid.x, y: center + mid.y)
          }

          // Report-only discovered machine nodes in outer ring (#1251, #1303).
          ForEach(Array(snapshot.remoteMachines.enumerated()), id: \.element.id) { index, machine in
            let pos = NetworkMapLayout.remoteMachinePosition(
              index: index, total: snapshot.remoteMachines.count, serverCount: snapshot.servers.count)
            machineNode(
              id: machine.id,
              title: machine.name,
              detail: machine.graphDetail,
              symbol: machine.symbolName,
              accessibilityLabel: machine.accessibilityLabel,
              identifier: "map.node.\(machine.name)"
            )
            .position(x: center + pos.x, y: center + pos.y)
          }
        }
        .frame(width: canvasSize, height: canvasSize)
        .dynamicTypeSize(.large)
        .scaleEffect(activeScale)
        .position(x: origin.x, y: origin.y)
      }
      .contentShape(Rectangle())
      .clipped()
      .simultaneousGesture(
        DragGesture(minimumDistance: 12)
          .updating($dragTranslation) { value, state, _ in
            state = value.translation
          }
          .onEnded { value in
            if abs(pinchScale - 1.0) <= 0.02 {
              model.applyPan(value.translation)
            }
          }
      )
      .simultaneousGesture(
        MagnifyGesture()
          .updating($pinchScale) { value, state, _ in
            state = value.magnification
          }
          .onEnded { value in
            model.applyZoom(value.magnification)
          }
      )
      .overlay(alignment: .bottomTrailing) {
        HStack(spacing: 20) {
          Button(snapshot.words.zoomOutLabel, systemImage: "minus") {
            withAnimation(motion) { model.zoomOut() }
          }
          .accessibilityIdentifier("map.zoomOut")
          Button(snapshot.words.zoomInLabel, systemImage: "plus") {
            withAnimation(motion) { model.zoomIn() }
          }
          .accessibilityIdentifier("map.zoomIn")
        }
        .labelStyle(.iconOnly)
        .buttonStyle(.borderless)
        .padding(.horizontal, 12)
        .frame(height: 40)
        .background(.regularMaterial, in: Capsule())
        .padding(8)
      }
    }
  }

  private func wireMidpoint(from start: CGPoint, to end: CGPoint, laneIndex: Int, laneCount: Int) -> CGPoint {
    let mid = CGPoint(x: (start.x + end.x) * 0.5, y: (start.y + end.y) * 0.5)
    guard laneCount > 1 else { return mid }
    let dx = end.x - start.x
    let dy = end.y - start.y
    let length = max(1, hypot(dx, dy))
    let perpX = -dy / length
    let perpY = dx / length
    let offset = (CGFloat(laneIndex) - CGFloat(laneCount - 1) / 2.0) * 68.0
    return CGPoint(x: mid.x + perpX * offset, y: mid.y + perpY * offset)
  }

  private func wires(_ snapshot: NetworkMapSnapshot, center: CGFloat) -> some View {
    Canvas { context, _ in
      context.translateBy(x: center, y: center)

      func drawWire(
        from start: CGPoint, via control: CGPoint, to end: CGPoint, dashed: Bool, muted: Bool, highlight: Bool
      ) {
        var path = Path()
        path.move(to: start)
        path.addQuadCurve(to: end, control: control)
        let color: Color = highlight ? .blue : (dashed || muted) ? .secondary : .teal
        let shading: GraphicsContext.Shading = .color(muted && !highlight ? color.opacity(0.55) : color)
        context.stroke(
          path,
          with: shading,
          style: StrokeStyle(lineWidth: highlight ? 3 : 2, lineJoin: .round, dash: dashed ? [5, 5] : []))

        // Directional arrowhead pointing toward the paired server.
        let angle = atan2(end.y - control.y, end.x - control.x)
        var arrow = Path()
        arrow.move(to: end)
        for sign in [-1.0, 1.0] {
          arrow.addLine(
            to: CGPoint(x: end.x - 10 * cos(angle + sign * 0.45), y: end.y - 10 * sin(angle + sign * 0.45)))
        }
        arrow.closeSubpath()
        context.fill(arrow, with: shading)
      }

      for (serverIndex, server) in snapshot.servers.enumerated() {
        let target = NetworkMapLayout.serverPosition(index: serverIndex, total: snapshot.servers.count)
        let angle = atan2(target.y, target.x)
        let start = CGPoint(x: cos(angle) * 34, y: sin(angle) * 28)
        let end = CGPoint(x: target.x - cos(angle) * 38, y: target.y - sin(angle) * 30)

        if server.connections.isEmpty {
          let mid = CGPoint(x: (start.x + end.x) * 0.5, y: (start.y + end.y) * 0.5)
          drawWire(
            from: start, via: mid, to: end, dashed: server.edgeDashed, muted: false,
            highlight: model.selection.discoveryGroupId == nil && model.selection.machineId == server.id)
        } else {
          for (connIndex, conn) in server.connections.enumerated() {
            let control = wireMidpoint(
              from: start, to: end, laneIndex: connIndex, laneCount: server.connections.count)
            let isSelected =
              model.selection.discoveryGroupId == nil && model.selection.machineId == server.id
              && model.selection.connectionId == conn.id
            drawWire(
              from: start, via: control, to: end, dashed: conn.edgeDashed, muted: conn.edgeMuted,
              highlight: isSelected)
          }
        }
      }

      // Authorised remote relationship wires (paired-to-paired and discovered machines).
      for rel in snapshot.remoteRelationships {
        let startCenter = NetworkMapLayout.point(for: rel.sourceId, in: snapshot)
        let endCenter = NetworkMapLayout.point(for: rel.targetId, in: snapshot)
        let angle = atan2(endCenter.y - startCenter.y, endCenter.x - startCenter.x)
        let start = CGPoint(x: startCenter.x + cos(angle) * 38, y: startCenter.y + sin(angle) * 30)
        let end = CGPoint(x: endCenter.x - cos(angle) * 38, y: endCenter.y - sin(angle) * 30)
        let mid = CGPoint(x: (start.x + end.x) * 0.5, y: (start.y + end.y) * 0.5)
        let selected =
          model.selection.discoveryGroupId == nil
          && (model.selection.machineId == rel.sourceId || model.selection.machineId == rel.targetId)
        drawWire(
          from: start, via: mid, to: end, dashed: rel.edgeDashed, muted: rel.edgeMuted, highlight: selected)
      }
    }
    .frame(width: 1000, height: 1000)
    .allowsHitTesting(false)
    .accessibilityHidden(true)
  }

  private func machineNode(
    id: String,
    title: String,
    detail: String,
    symbol: String,
    accessibilityLabel: String,
    identifier: String
  ) -> some View {
    let selected = model.selection.discoveryGroupId == nil && model.selection.machineId == id
    return Button {
      withAnimation(motion) {
        model.selectMachine(id)
      }
    } label: {
      VStack(spacing: 3) {
        Label(title, systemImage: symbol)
          .font(.subheadline.bold())
        Text(verbatim: detail)
          .font(.caption)
          .opacity(0.85)
      }
      .fixedSize()
      .padding(.horizontal, 13)
      .padding(.vertical, 9)
      .foregroundStyle(selected ? Color.white : Color.primary)
      .background(
        selected ? Color.indigo : Color(uiColor: .secondarySystemGroupedBackground),
        in: .rect(cornerRadius: 16)
      )
      .shadow(color: .black.opacity(0.1), radius: 4, y: 2)
    }
    .buttonStyle(.plain)
    .accessibilityLabel(accessibilityLabel)
    .accessibilityAddTraits(selected ? .isSelected : [])
    .accessibilityIdentifier(identifier)
  }

  // MARK: Interactive bottom sheet

  private var inspector: some View {
    let words = model.snapshot?.words ?? networkMapWords()
    return VStack(spacing: 0) {
      HStack(spacing: 6) {
        Text(verbatim: model.inspectorTitle)
          .font(.title3.bold())
          .lineLimit(2)
          .minimumScaleFactor(0.85)
          .accessibilityAddTraits(.isHeader)
          .accessibilityFocused($headingFocused)
          .accessibilityIdentifier("map.title")
        Spacer()
        Button(words.lowerSheetLabel, systemImage: "chevron.down") {
          withAnimation(motion) { model.lowerSheet() }
        }
        .disabled(model.sheetLevel == .collapsed)
        .accessibilityIdentifier("map.lower")
        Button(words.raiseSheetLabel, systemImage: "chevron.up") {
          withAnimation(motion) { model.raiseSheet() }
        }
        .disabled(model.sheetLevel == .expanded)
        .accessibilityIdentifier("map.raise")
      }
      .labelStyle(.iconOnly)
      .buttonStyle(.bordered)
      .buttonBorderShape(.circle)
      .padding(.top, 18)
      .padding(.horizontal, 18)
      .padding(.bottom, 6)

      if let failure = model.checkError ?? model.remoteDetailError {
        Banner(text: failure)
          .accessibilityIdentifier("map.sheet.errorBanner")
      }

      ScrollView {
        if let snapshot = model.snapshot {
          VStack(alignment: .leading, spacing: 10) {
            if let banner = snapshot.freshnessBanner {
              callout(banner, symbol: "clock")
                .accessibilityIdentifier("map.sheet.freshness")
            }
            if let lowDataBanner = snapshot.lowDataBanner {
              callout(lowDataBanner, symbol: "antenna.radiowaves.left.and.right.slash")
                .accessibilityIdentifier("map.sheet.lowData")
            }

            if model.showingCoverage {
              coverageSheetContent(snapshot)
            } else if let group = model.selectedDiscoveryGroup {
              discoveryGroupSheetContent(group, words: snapshot.words)
            } else if let server = model.selectedServer {
              serverSheetContent(server, snapshot: snapshot)
            } else if let remoteMachine = model.selectedRemoteMachine {
              remoteMachineSheetContent(remoteMachine, snapshot: snapshot)
            } else {
              phoneSheetContent(snapshot)
            }
          }
          .frame(maxWidth: .infinity, alignment: .leading)
          .padding(.horizontal, 20)
          .padding(.bottom, 16)
        }
      }
      .id(model.showingCoverage ? "coverage" : (model.selection.discoveryGroupId ?? model.selection.machineId))
    }
  }

  @ViewBuilder
  private func discoveryGroupSheetContent(_ group: NetworkMapDiscoveryGroup, words: NetworkMapWords) -> some View {
    LabeledContent(words.discoveryObserverLabel, value: group.observerLabel)
      .font(.subheadline)
      .accessibilityIdentifier("map.group.observer")
    LabeledContent(words.discoveryAgeLabel, value: group.ageLabel)
      .font(.subheadline)
      .accessibilityIdentifier("map.group.age")
    VStack(alignment: .leading, spacing: 3) {
      Text(verbatim: words.discoveryLimitsLabel)
        .font(.subheadline.bold())
      Text(verbatim: group.limitsNote)
        .font(.footnote)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier("map.group.limits")
    }

    Divider()
    Text(verbatim: words.discoveryMembersHeading)
      .font(.headline)
    ForEach(group.members, id: \.serverId) { member in
      Button {
        withAnimation(motion) { model.selectMachine(member.serverId) }
      } label: {
        HStack {
          VStack(alignment: .leading, spacing: 2) {
            Text(verbatim: member.serverName).foregroundStyle(.primary)
            Text(verbatim: member.ageLabel).font(.caption).foregroundStyle(.secondary)
            if let pathNote = member.pathNote {
              Text(verbatim: pathNote)
                .font(.caption)
                .foregroundStyle(member.usesRelay ? .orange : .secondary)
            }
          }
          Spacer()
          Image(systemName: "chevron.forward").font(.footnote).foregroundStyle(.secondary)
        }
        .frame(minHeight: 38)
        .contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .accessibilityLabel(member.accessibilityLabel)
      .accessibilityIdentifier("map.group.member.\(member.serverId)")
    }

    if model.sheetLevel == .expanded, group.hasSensitiveDetails {
      Divider()
      sensitiveDetailsControls(words: words)
    } else if model.sheetLevel == .half, group.hasSensitiveDetails {
      Button(words.showEvidenceLabel) {
        withAnimation(motion) { model.sheetLevel = .expanded }
      }
      .accessibilityIdentifier("map.showEvidence")
    }
  }

  @ViewBuilder
  private func phoneSheetContent(_ snapshot: NetworkMapSnapshot) -> some View {
    Text(verbatim: snapshot.phone.summary)
      .font(.headline)
      .accessibilityIdentifier("map.sheet.summary")

    if let banner = snapshot.discoveryBanner {
      denialBanner(banner)
    }

    if model.sheetLevel == .expanded {
      Divider()
      Text(verbatim: snapshot.words.localObservationsHeading).font(.headline)
      Text(verbatim: snapshot.phone.expandedNote)
        .font(.subheadline)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier("map.sheet.evidence")
    }

    if model.sheetLevel != .collapsed {
      Text(verbatim: snapshot.words.pairedServersHeading)
        .font(.headline)
        .padding(.top, 4)
      if snapshot.servers.isEmpty {
        Text(verbatim: snapshot.words.emptyServersMessage)
          .font(.subheadline)
          .foregroundStyle(.secondary)
      } else {
        ForEach(snapshot.servers, id: \.id) { server in
          Button {
            withAnimation(motion) { model.selectMachine(server.id) }
          } label: {
            HStack {
              VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: server.name).foregroundStyle(.primary)
                Text(verbatim: server.collapsedSummary).font(.caption).foregroundStyle(.secondary)
              }
              Spacer()
              Image(systemName: "chevron.forward").font(.footnote).foregroundStyle(.secondary)
            }
            .frame(minHeight: 38)
            .contentShape(Rectangle())
          }
          .buttonStyle(.plain)
          .accessibilityLabel(server.accessibilityLabel)
          .accessibilityIdentifier("map.related.\(server.name)")
        }
      }
      if model.sheetLevel == .half {
        Button(snapshot.words.showEvidenceLabel) {
          withAnimation(motion) { model.sheetLevel = .expanded }
        }
        .accessibilityIdentifier("map.showEvidence")
      }
    }
  }

  @ViewBuilder
  private func serverSheetContent(_ server: NetworkMapServer, snapshot: NetworkMapSnapshot) -> some View {
    Text(verbatim: server.directionLabel)
      .font(.subheadline)
      .foregroundStyle(.secondary)
      .accessibilityIdentifier("map.sheet.direction")

    if model.sheetLevel == .collapsed {
      Text(verbatim: server.collapsedSummary)
        .font(.headline)
        .accessibilityIdentifier("map.sheet.summary")
      if let note = server.collapsedNote {
        Text(verbatim: note)
          .font(.footnote)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier("map.sheet.note")
      }
    } else {
      // Half-height and expanded: native connection cards (Design A from #1275).
      if server.connections.isEmpty {
        Text(verbatim: server.collapsedSummary)
          .font(.headline)
          .accessibilityIdentifier("map.sheet.summary")
      } else {
        ForEach(server.connections, id: \.id) { conn in
          connectionCard(conn, server: server)
        }
        if let selected = model.selectedConnection, let event = selected.recentEvent {
          callout(event, symbol: "clock")
            .accessibilityIdentifier("map.sheet.recentEvent")
        }
      }

      if let selected = model.selectedConnection, let badge = selected.reconciliationBadge {
        callout(selected.reconciliationSummary ?? badge, symbol: "arrow.left.arrow.right")
          .accessibilityIdentifier("map.sheet.reconciliation")
      }
      if let unmatched = server.unmatchedAccountsNote {
        Text(verbatim: unmatched)
          .font(.footnote)
          .foregroundStyle(.secondary)
          .accessibilityIdentifier("map.sheet.unmatched")
      }

      if model.sheetLevel == .expanded {
        expandedEvidence(server: server, connection: model.selectedConnection, words: snapshot.words)
      }

      if !server.remoteRelationships.isEmpty {
        Text(verbatim: snapshot.words.reportedConnectionsHeading)
          .font(.headline)
          .padding(.top, 4)
        ForEach(server.remoteRelationships, id: \.id) { rel in
          remoteRelationshipCard(rel, words: snapshot.words)
        }
      }

      Text(verbatim: snapshot.words.relatedMachinesHeading)
        .font(.headline)
        .padding(.top, 4)
      Button {
        withAnimation(motion) { model.selectMachine(snapshot.phone.id) }
      } label: {
        HStack {
          Text(verbatim: snapshot.phone.name).foregroundStyle(.primary)
          Spacer()
          Image(systemName: "chevron.forward").font(.footnote).foregroundStyle(.secondary)
        }
        .frame(minHeight: 36)
        .contentShape(Rectangle())
      }
      .buttonStyle(.plain)
      .accessibilityIdentifier("map.related.phone")

      ForEach(server.relatedMachines, id: \.id) { peer in
        Button {
          withAnimation(motion) { model.selectMachine(peer.id) }
        } label: {
          HStack {
            Text(verbatim: peer.name).foregroundStyle(.primary)
            Spacer()
            Image(systemName: "chevron.forward").font(.footnote).foregroundStyle(.secondary)
          }
          .frame(minHeight: 36)
          .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityIdentifier("map.related.\(peer.name)")
      }

      if model.sheetLevel == .half {
        Button(snapshot.words.showEvidenceLabel) {
          withAnimation(motion) { model.sheetLevel = .expanded }
        }
        .accessibilityIdentifier("map.showEvidence")
      }
    }
  }

  private func connectionCard(_ conn: NetworkMapConnection, server: NetworkMapServer) -> some View {
    let chosen = model.selectedConnection?.id == conn.id
    return VStack(alignment: .leading, spacing: 6) {
      Button {
        withAnimation(motion) {
          model.selectMachine(server.id, connectionId: conn.id)
        }
      } label: {
        VStack(alignment: .leading, spacing: 4) {
          HStack {
            Text(verbatim: conn.badge)
              .font(.headline)
              .frame(width: 30, height: 28)
              .foregroundStyle(chosen ? Color.white : Color.primary)
              .background(chosen ? Color.indigo : Color.secondary.opacity(0.14), in: .rect(cornerRadius: 8))
            Text(verbatim: conn.routeLabel)
              .font(.headline)
              .foregroundStyle(.primary)
            Spacer()
            Text(verbatim: conn.cardStatusLabel)
              .font(.caption.weight(.semibold))
              .foregroundStyle(.secondary)
          }
          Text(verbatim: conn.backupLabel)
            .font(.subheadline)
            .foregroundStyle(.secondary)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(
          chosen ? Color.indigo.opacity(0.08) : Color.secondary.opacity(0.08),
          in: .rect(cornerRadius: 15)
        )
        .overlay {
          if chosen {
            RoundedRectangle(cornerRadius: 15).stroke(.indigo, lineWidth: 2)
          }
        }
      }
      .buttonStyle(.plain)
      .accessibilityLabel(conn.accessibilityLabel)
      .accessibilityAddTraits(chosen ? .isSelected : [])
      .accessibilityIdentifier("map.card.\(conn.badge)")

      if let repId = conn.replacementConnectionId, let repLabel = conn.replacementActionLabel {
        Button(repLabel) {
          withAnimation(motion) {
            model.selectMachine(server.id, connectionId: repId)
          }
        }
        .font(.subheadline)
        .buttonStyle(.bordered)
        .controlSize(.small)
        .accessibilityIdentifier("map.card.\(conn.badge).replacement")
      }
    }
  }

  @ViewBuilder
  private func expandedEvidence(
    server: NetworkMapServer,
    connection: NetworkMapConnection?,
    words: NetworkMapWords
  ) -> some View {
    Divider()
    VStack(alignment: .leading, spacing: 10) {
      Text(verbatim: words.localObservationsHeading)
        .font(.headline)
        .accessibilityIdentifier("map.evidence.heading")

      if let conn = connection {
        Text(verbatim: conn.primaryPathDetail)
          .font(.subheadline)
          .accessibilityIdentifier("map.evidence.primary")

        if !conn.relayLegs.isEmpty {
          ForEach(Array(conn.relayLegs.enumerated()), id: \.offset) { _, leg in
            Text(verbatim: leg)
              .font(.footnote)
              .foregroundStyle(.secondary)
          }
        }

        if !conn.backupDetails.isEmpty {
          ForEach(Array(conn.backupDetails.enumerated()), id: \.offset) { _, detail in
            Text(verbatim: detail)
              .font(.footnote)
              .foregroundStyle(.secondary)
          }
        }

        // Permitted local measurements (#1252, #1302).
        Text(verbatim: words.measurementsHeading)
          .font(.subheadline.bold())
          .padding(.top, 2)
        LabeledContent(words.latencyLabel, value: conn.primaryLatencyLabel)
          .font(.footnote)
          .accessibilityIdentifier("map.evidence.latency")
        LabeledContent(words.packetLossLabel, value: conn.primaryLossLabel)
          .font(.footnote)
          .accessibilityIdentifier("map.evidence.loss")
        LabeledContent(words.trafficLabel, value: conn.trafficRateLabel)
          .font(.footnote)
          .accessibilityIdentifier("map.evidence.traffic")
        Text(verbatim: words.trafficNote)
          .font(.caption2)
          .foregroundStyle(.secondary)

        if !conn.attributedAccounts.isEmpty {
          Text(verbatim: words.attributedAccountsHeading)
            .font(.subheadline.bold())
            .padding(.top, 2)
          if let note = conn.reconciliationNote {
            Text(verbatim: note)
              .font(.footnote)
              .foregroundStyle(.orange)
          }
          ForEach(Array(conn.attributedAccounts.enumerated()), id: \.offset) { _, account in
            VStack(alignment: .leading, spacing: 2) {
              Text(verbatim: account.headingLabel)
                .font(.footnote.bold())
              Text(verbatim: account.summary)
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
          }
        }

        if !conn.missingEvidence.isEmpty {
          ForEach(Array(conn.missingEvidence.enumerated()), id: \.offset) { _, missing in
            Text(verbatim: missing)
              .font(.footnote)
              .foregroundStyle(.orange)
          }
        }

        recentChangesSection(events: conn.historyEvents, words: words)
      } else {
        Text(verbatim: server.collapsedSummary)
          .font(.subheadline)
          .foregroundStyle(.secondary)

        recentChangesSection(events: server.historyEvents, words: words)
      }

      // Access standing (separate from connectivity).
      LabeledContent(words.accessLabel, value: server.accessLabel)
        .font(.subheadline)
        .accessibilityIdentifier("map.evidence.access")
      if let remedy = server.accessRemedy {
        Text(verbatim: remedy)
          .font(.footnote)
          .foregroundStyle(.orange)
      }

      // Offered ways (redacted categories only by default).
      Text(verbatim: words.offeredWaysHeading)
        .font(.subheadline.bold())
        .padding(.top, 2)
      Text(verbatim: server.offeredWaysSummary)
        .font(.footnote)
        .accessibilityIdentifier("map.evidence.offeredWays")
      Text(verbatim: words.offeredWaysNote)
        .font(.caption2)
        .foregroundStyle(.secondary)

      if !server.discoveryGroupLabels.isEmpty {
        Text(verbatim: words.discoveryHeading)
          .font(.subheadline.bold())
          .padding(.top, 2)
        ForEach(Array(server.discoveryGroupLabels.enumerated()), id: \.offset) { _, label in
          Text(verbatim: label)
            .font(.footnote)
            .foregroundStyle(.secondary)
        }
      }

      // Attempts (separate from offered ways and explicit checks).
      Text(verbatim: words.attemptsHeading)
        .font(.subheadline.bold())
        .padding(.top, 2)
      if server.attempts.isEmpty {
        Text(verbatim: words.noAttemptsMessage)
          .font(.footnote)
          .foregroundStyle(.secondary)
      } else {
        ForEach(Array(server.attempts.enumerated()), id: \.offset) { _, attempt in
          Text(verbatim: attempt)
            .font(.footnote)
            .foregroundStyle(.secondary)
        }
      }

      // Explicit connectivity check (outgoing pairings only; never turns a check into a live path).
      Text(verbatim: words.explicitCheckHeading)
        .font(.subheadline.bold())
        .padding(.top, 2)
      Text(verbatim: server.checkStandingLabel)
        .font(.footnote)
        .foregroundStyle(.secondary)
        .accessibilityIdentifier("map.evidence.checkStanding")
      if server.canCheckConnectivity {
        Button(words.checkConnectivityLabel) {
          Task { await model.checkConnectivity(server) }
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .disabled(server.isCheckingConnectivity)
        .accessibilityIdentifier("map.evidence.checkConnectivity")
      }

      if let recovery = server.recoveryNote {
        Text(verbatim: words.recoveryHeading)
          .font(.subheadline.bold())
          .padding(.top, 2)
        Text(verbatim: recovery)
          .font(.footnote)
          .foregroundStyle(.orange)
      }

      if let conn = connection {
        evidenceLimitationsSection(limitations: conn.evidenceLimitations, words: words)
      } else {
        evidenceLimitationsSection(limitations: server.evidenceLimitations, words: words)
      }

      Divider()
      // On-demand sensitive details reveal + strictly redacted diagnostics copy.
      HStack(spacing: 10) {
        if server.hasSensitiveDetails {
          sensitiveDetailsToggleButton(words: words)
        }

        Button(model.copiedDiagnostics ? words.copiedDiagnosticsLabel : words.copyDiagnosticsLabel) {
          UIPasteboard.general.string = model.copyDiagnostics()
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .accessibilityIdentifier("map.evidence.copyDiagnostics")
      }

      if let revealed = model.revealedDetails {
        revealedDetailsBox(revealed, words: words)
      }
    }
    Divider()
  }

  @ViewBuilder
  private func recentChangesSection(events: [NetworkMapHistoryEvent], words: NetworkMapWords) -> some View {
    Text(verbatim: words.recentChangesHeading)
      .font(.subheadline.bold())
      .padding(.top, 2)
    if events.isEmpty {
      Text(verbatim: words.noRecentChangesMessage)
        .font(.footnote)
        .foregroundStyle(.secondary)
    } else {
      ForEach(events, id: \.sequence) { event in
        VStack(alignment: .leading, spacing: 2) {
          Button {
            model.toggleHistoryEvent(event.sequence)
          } label: {
            HStack {
              Text(verbatim: event.summary)
                .font(.footnote)
                .foregroundStyle(.primary)
                .multilineTextAlignment(.leading)
              Spacer()
              Image(
                systemName: model.selectedHistorySequence == event.sequence ? "chevron.up" : "chevron.down"
              )
              .font(.caption2)
              .foregroundStyle(.secondary)
            }
            .contentShape(Rectangle())
          }
          .buttonStyle(.plain)
          .accessibilityIdentifier("map.history.\(event.sequence)")

          if model.selectedHistorySequence == event.sequence {
            Text(verbatim: event.explanation)
              .font(.caption)
              .foregroundStyle(.secondary)
              .padding(.top, 2)
              .accessibilityIdentifier("map.history.explanation.\(event.sequence)")
          }
        }
      }
    }
  }

  @ViewBuilder
  private func evidenceLimitationsSection(limitations: [String], words: NetworkMapWords) -> some View {
    if !limitations.isEmpty {
      Text(verbatim: words.evidenceLimitationsHeading)
        .font(.subheadline.bold())
        .padding(.top, 2)
      ForEach(Array(limitations.enumerated()), id: \.offset) { _, note in
        Text(verbatim: note)
          .font(.footnote)
          .foregroundStyle(.secondary)
      }
    }
  }

  private func sensitiveDetailsToggleButton(words: NetworkMapWords) -> some View {
    Button(model.revealedDetails == nil ? words.showNetworkDetailsLabel : words.hideNetworkDetailsLabel) {
      withAnimation(motion) {
        model.toggleDetails()
      }
    }
    .buttonStyle(.bordered)
    .controlSize(.small)
    .accessibilityIdentifier("map.evidence.toggleDetails")
  }

  @ViewBuilder
  private func sensitiveDetailsControls(words: NetworkMapWords) -> some View {
    sensitiveDetailsToggleButton(words: words)

    if let revealed = model.revealedDetails {
      revealedDetailsBox(revealed, words: words)
    }
  }

  private func revealedDetailsBox(
    _ revealed: NetworkMapSensitiveDetails,
    words: NetworkMapWords
  ) -> some View {
    VStack(alignment: .leading, spacing: 6) {
      Text(verbatim: revealed.heading)
        .font(.subheadline.bold())
      if !revealed.offeredWays.isEmpty {
        ForEach(Array(revealed.offeredWays.enumerated()), id: \.offset) { _, way in
          Text(verbatim: way)
            .font(.footnote.monospaced())
            .foregroundStyle(.primary)
        }
      }
      if !revealed.discoveryInterfaces.isEmpty {
        Text(verbatim: words.discoveryInterfaceLabel)
          .font(.caption.bold())
          .foregroundStyle(.secondary)
        ForEach(Array(revealed.discoveryInterfaces.enumerated()), id: \.offset) { _, iface in
          Text(verbatim: iface)
            .font(.footnote.monospaced())
            .foregroundStyle(.primary)
        }
      }
      if let empty = revealed.emptyMessage {
        Text(verbatim: empty)
          .font(.footnote)
          .foregroundStyle(.secondary)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(10)
    .background(Color.secondary.opacity(0.08), in: .rect(cornerRadius: 10))
    .accessibilityIdentifier("map.evidence.revealedDetails")
  }

  private func callout(_ text: String, symbol: String) -> some View {
    Label(text, systemImage: symbol)
      .font(.subheadline)
      .frame(maxWidth: .infinity, alignment: .leading)
      .padding(10)
      .background(.blue.opacity(0.09), in: .rect(cornerRadius: 12))
  }

  // MARK: Coverage & Remote machine inspector (#1303)

  @ViewBuilder
  private func coverageSheetContent(_ snapshot: NetworkMapSnapshot) -> some View {
    HStack {
      Text(verbatim: snapshot.coverageSummary)
        .font(.headline)
        .accessibilityIdentifier("map.coverage.summary")
      Spacer()
      Button("Done") {
        withAnimation(motion) { model.closeCoverage() }
      }
      .buttonStyle(.bordered)
      .controlSize(.small)
      .accessibilityIdentifier("map.coverage.done")
    }
    Text(verbatim: snapshot.coverageNote)
      .font(.footnote)
      .foregroundStyle(.secondary)
      .accessibilityIdentifier("map.coverage.note")

    Divider()
    ForEach(snapshot.coverage, id: \.reporterId) { entry in
      VStack(alignment: .leading, spacing: 3) {
        HStack {
          Text(verbatim: entry.reporterName).font(.subheadline.bold())
          Spacer()
          if let age = entry.lastProgressAgeLabel {
            Text(verbatim: age).font(.caption).foregroundStyle(.secondary)
          }
        }
        Text(verbatim: entry.statusLabel)
          .font(.footnote)
          .foregroundStyle(entry.state == .reporting ? Color.secondary : Color.orange)
        if let stale = entry.staleNote {
          Text(verbatim: stale)
            .font(.caption)
            .foregroundStyle(.secondary)
        }
      }
      .frame(maxWidth: .infinity, alignment: .leading)
      .padding(10)
      .background(Color.secondary.opacity(0.08), in: .rect(cornerRadius: 10))
      .accessibilityElement(children: .combine)
      .accessibilityLabel(entry.accessibilityLabel)
      .accessibilityIdentifier("map.coverage.row.\(entry.reporterName)")
    }
  }

  @ViewBuilder
  private func remoteMachineSheetContent(_ machine: NetworkMapRemoteMachine, snapshot: NetworkMapSnapshot) -> some View
  {
    HStack(spacing: 8) {
      Text(verbatim: machine.badge)
        .font(.caption.weight(.semibold))
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(Color.secondary.opacity(0.16), in: Capsule())
        .accessibilityIdentifier("map.remote.badge")
      Text(verbatim: machine.nodeDetail)
        .font(.subheadline)
        .foregroundStyle(.secondary)
    }

    Text(verbatim: machine.collapsedSummary)
      .font(.headline)
      .accessibilityIdentifier("map.sheet.summary")

    Text(verbatim: machine.noAccessNote)
      .font(.footnote)
      .foregroundStyle(.secondary)
      .accessibilityIdentifier("map.remote.noAccess")

    if let staleNote = machine.staleNote {
      callout(staleNote, symbol: "clock.badge.exclamationmark")
        .accessibilityIdentifier("map.remote.stale")
    }

    if !machine.reportedByLabels.isEmpty {
      Text(verbatim: snapshot.words.reportedByHeading)
        .font(.subheadline.bold())
        .padding(.top, 2)
      ForEach(Array(machine.reportedByLabels.enumerated()), id: \.offset) { _, line in
        Text(verbatim: line)
          .font(.footnote)
          .foregroundStyle(.secondary)
      }
    }

    if !machine.relationships.isEmpty {
      Divider()
      Text(verbatim: snapshot.words.reportedConnectionsHeading)
        .font(.headline)
      ForEach(machine.relationships, id: \.id) { rel in
        remoteRelationshipCard(rel, words: snapshot.words)
      }
    }

    Divider()
    Button(model.copiedDiagnostics ? snapshot.words.copiedDiagnosticsLabel : snapshot.words.copyDiagnosticsLabel) {
      UIPasteboard.general.string = model.copyDiagnostics()
    }
    .buttonStyle(.bordered)
    .controlSize(.small)
    .accessibilityIdentifier("map.evidence.copyDiagnostics")
  }

  @ViewBuilder
  private func remoteRelationshipCard(_ rel: NetworkMapRemoteRelationship, words: NetworkMapWords) -> some View {
    VStack(alignment: .leading, spacing: 6) {
      HStack {
        Text(verbatim: rel.directionLabel).font(.subheadline.bold())
        Spacer()
        Text(verbatim: rel.connectivityLabel)
          .font(.caption.weight(.semibold))
          .foregroundStyle(rel.stale ? Color.orange : Color.secondary)
      }

      if let disagreement = rel.disagreementSummary {
        callout(disagreement, symbol: "exclamationmark.triangle")
          .accessibilityIdentifier("map.remote.disagreement")
      }
      if let unmatched = rel.unmatchedNote {
        Text(verbatim: unmatched)
          .font(.caption)
          .foregroundStyle(.secondary)
      }
      if let staleNote = rel.staleNote {
        Text(verbatim: staleNote)
          .font(.caption)
          .foregroundStyle(.secondary)
      }

      ForEach(rel.connections, id: \.id) { conn in
        VStack(alignment: .leading, spacing: 4) {
          HStack {
            Text(verbatim: conn.badge)
              .font(.caption.bold())
              .frame(width: 24, height: 22)
              .background(Color.secondary.opacity(0.14), in: .rect(cornerRadius: 6))
            Text(verbatim: conn.routeLabel).font(.subheadline.weight(.medium))
            Spacer()
            Text(verbatim: conn.latencyLabel).font(.caption).foregroundStyle(.secondary)
          }
          Text(verbatim: conn.backupLabel)
            .font(.caption)
            .foregroundStyle(.secondary)
          if let reconciliation = conn.reconciliationLabel {
            Text(verbatim: reconciliation)
              .font(.caption)
              .foregroundStyle(conn.reportsDiffer ? Color.orange : Color.secondary)
          }
          ForEach(Array(conn.accounts.enumerated()), id: \.offset) { _, account in
            Text(verbatim: account.inlineSummary)
              .font(.caption)
              .foregroundStyle(.secondary)
          }

          if conn.canRevealDetails, let targetId = conn.detailTargetId {
            let isRevealed = model.revealedRemoteDetailTargetId == targetId && model.revealedRemoteDetails != nil
            let isLoading = model.revealedRemoteDetailTargetId == targetId && model.isLoadingRemoteDetails
            Button(
              isLoading
                ? words.loadingDetailsLabel
                : (isRevealed ? words.hideNetworkDetailsLabel : words.showNetworkDetailsLabel)
            ) {
              Task { await model.revealRemoteDetails(targetId: targetId) }
            }
            .buttonStyle(.bordered)
            .controlSize(.small)
            .disabled(isLoading)
            .accessibilityIdentifier("map.remote.toggleDetails.\(conn.badge)")

            if isRevealed, let revealed = model.revealedRemoteDetails {
              revealedRemoteDetailsBox(revealed, words: words)
            }
          }
        }
        .padding(8)
        .background(Color.secondary.opacity(0.06), in: .rect(cornerRadius: 10))
      }

      if !rel.recentChanges.isEmpty {
        recentChangesSection(events: rel.recentChanges, words: words)
      } else {
        Text(verbatim: rel.emptyHistoryNote)
          .font(.caption)
          .foregroundStyle(.secondary)
      }
      if let gap = rel.historyGapNote {
        Text(verbatim: gap)
          .font(.caption)
          .foregroundStyle(.orange)
      }
      Text(verbatim: rel.latencyLocalOnlyNote)
        .font(.caption2)
        .foregroundStyle(.secondary)
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(10)
    .background(Color.secondary.opacity(0.08), in: .rect(cornerRadius: 12))
  }

  private func revealedRemoteDetailsBox(
    _ revealed: NetworkMapRemoteConnectionDetails,
    words: NetworkMapWords
  ) -> some View {
    VStack(alignment: .leading, spacing: 6) {
      Text(verbatim: revealed.heading).font(.caption.bold())
      Text(verbatim: revealed.attributionLabel).font(.caption2).foregroundStyle(.secondary)
      if let primary = revealed.primaryDetail {
        Text(verbatim: primary).font(.caption)
      }
      ForEach(Array(revealed.backupDetails.enumerated()), id: \.offset) { _, backup in
        Text(verbatim: backup).font(.caption).foregroundStyle(.secondary)
      }
      if !revealed.addresses.isEmpty {
        Text(verbatim: words.remoteAddressesHeading).font(.caption2.bold()).foregroundStyle(.secondary)
        ForEach(Array(revealed.addresses.enumerated()), id: \.offset) { _, addr in
          Text(verbatim: addr).font(.caption.monospaced())
        }
      }
      if !revealed.interfaces.isEmpty {
        Text(verbatim: words.remoteInterfacesHeading).font(.caption2.bold()).foregroundStyle(.secondary)
        ForEach(Array(revealed.interfaces.enumerated()), id: \.offset) { _, iface in
          Text(verbatim: iface).font(.caption.monospaced())
        }
      }
      if !revealed.observations.isEmpty {
        Text(verbatim: words.remoteObservationsHeading).font(.caption2.bold()).foregroundStyle(.secondary)
        ForEach(Array(revealed.observations.enumerated()), id: \.offset) { _, obs in
          VStack(alignment: .leading, spacing: 2) {
            Text(verbatim: obs.headingLabel).font(.caption.bold())
            Text(verbatim: obs.value).font(.caption)
            if let note = obs.flowCarriageNote {
              Text(verbatim: note).font(.caption2).foregroundStyle(.secondary)
            }
          }
          .accessibilityElement(children: .combine)
          .accessibilityIdentifier("map.remote.observation.\(obs.kindLabel)")
        }
      }
      if let empty = revealed.emptyMessage {
        Text(verbatim: empty).font(.caption).foregroundStyle(.secondary)
      }
    }
    .frame(maxWidth: .infinity, alignment: .leading)
    .padding(8)
    .background(Color.secondary.opacity(0.08), in: .rect(cornerRadius: 8))
    .accessibilityElement(children: .contain)
    .accessibilityIdentifier("map.remote.revealedDetails")
  }
}
