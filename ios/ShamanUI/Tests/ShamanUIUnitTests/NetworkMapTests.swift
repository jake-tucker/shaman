import CoreGraphics
import ShamanCore
import Testing

@testable import ShamanUI

@Suite("NetworkMapModel")
@MainActor
struct NetworkMapTests {
  @Test("Phone-centred and server-focused entries keep outlook and sessions unchanged")
  func entryPointsLeaveOutlookAndSessionsUnchanged() async throws {
    let core = FakeCore(.networkMap)
    let window = core.window() as! FakeWindow
    let initialOutlook = window.outlookNow()

    let phoneMap = NetworkMapModel(device: core, focusRemote: nil)
    let followPhone = Task { await phoneMap.follow() }
    defer { followPhone.cancel() }

    try await waitUntil { phoneMap.snapshot != nil }
    #expect(phoneMap.selection.machineId == NetworkMapModel.phoneNodeId)
    #expect(phoneMap.sheetLevel == .collapsed)
    #expect(phoneMap.snapshot?.servers.count == 4)
    #expect(phoneMap.snapshot?.servers.first(where: { $0.name == "scratch" })?.standing == .idle)

    let studioRow = try #require(phoneMap.snapshot?.servers.first(where: { $0.name == "Studio" }))
    let focusedMap = NetworkMapModel(device: core, focusRemote: studioRow.remote)
    let followFocused = Task { await focusedMap.follow() }
    defer { followFocused.cancel() }

    try await waitUntil { focusedMap.selectedServer?.name == "Studio" }
    #expect(focusedMap.sheetLevel == .half)
    #expect(focusedMap.selectedConnection?.badge == "A")

    // Outlook and open sessions remain completely unchanged.
    #expect(window.outlookNow() == initialOutlook)
    #expect(window.opened.withLock { $0.isEmpty })
  }

  @Test("Two windows share observations with independent pan, zoom, selection, history, and sheet state")
  func independentPerWindowStateOverSharedObservations() async throws {
    let core = FakeCore(.networkMap)
    let mapA = NetworkMapModel(device: core)
    let mapB = NetworkMapModel(device: core)
    let taskA = Task { await mapA.follow() }
    let taskB = Task { await mapB.follow() }
    defer {
      taskA.cancel()
      taskB.cancel()
    }

    try await waitUntil { mapA.snapshot != nil && mapB.snapshot != nil }
    let studio = try #require(mapA.snapshot?.servers.first(where: { $0.name == "Studio" }))
    let scratch = try #require(mapB.snapshot?.servers.first(where: { $0.name == "scratch" }))

    mapA.selectMachine(studio.id)
    mapA.applyPan(CGSize(width: 42, height: -18))
    mapA.zoomIn()
    mapA.raiseSheet()

    mapB.selectMachine(scratch.id)
    mapB.zoomOut()
    mapB.togglePresentationMode()

    #expect(mapA.selectedServer?.name == "Studio")
    #expect(mapA.selection.pan == CGSize(width: 42, height: -18))
    #expect(mapA.selection.zoom > 1.0)
    #expect(mapA.sheetLevel == .expanded)
    #expect(mapA.presentationMode == .graph)

    #expect(mapB.selectedServer?.name == "scratch")
    #expect(mapB.selection.pan == .zero)
    #expect(mapB.selection.zoom < 1.0)
    #expect(mapB.sheetLevel == .half)
    #expect(mapB.presentationMode == .list)

    // Both receive the shared handoff update without disturbing each other's navigation.
    core.triggerNetworkMapHandoff()
    try await waitUntil {
      mapA.selectedConnection?.routeLabel.contains("Relay") == true
        && mapB.snapshot?.servers.first(where: { $0.name == "Studio" })?.connections.first?.routeLabel.contains("Relay")
          == true
    }
    #expect(mapA.selectedServer?.name == "Studio")
    #expect(mapB.selectedServer?.name == "scratch")
  }

  @Test("Backup promotion keeps A selected, leaves B direct, and replacement keeps ended A separate from C")
  func handoffAndReplacementPreservation() async throws {
    let core = FakeCore(.networkMap)
    let model = NetworkMapModel(device: core, focusRemote: "Studio")
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.selectedConnection?.badge == "A" }
    #expect(model.selectedConnection?.routeLabel == "Direct · QUIC")
    #expect(model.selectedConnection?.hasReadyBackup == true)
    let initialB = try #require(model.selectedServer?.connections.first(where: { $0.badge == "B" }))
    #expect(initialB.routeLabel == "Direct · TCP")

    // Promote A's validated relay backup atomically.
    core.triggerNetworkMapHandoff()
    try await waitUntil { model.selectedConnection?.routeLabel.contains("Relay") == true }
    #expect(model.selectedConnection?.badge == "A")
    #expect(model.selectedConnection?.hasReadyBackup == false)
    #expect(model.selectedConnection?.backupLabel == "No backup")
    let handoffB = try #require(model.selectedServer?.connections.first(where: { $0.badge == "B" }))
    #expect(handoffB.routeLabel == "Direct · TCP")

    // End A and open replacement C; A stays selected and ended separately from C.
    core.triggerNetworkMapReplacement()
    try await waitUntil { model.selectedConnection?.state == .ended }
    #expect(model.selectedConnection?.badge == "A")
    #expect(model.selectedConnection?.backupLabel == "Replaced by C")
    let replacementId = try #require(model.selectedConnection?.replacementConnectionId)
    let connC = try #require(model.selectedServer?.connections.first(where: { $0.id == replacementId }))
    #expect(connC.badge == "C")
    #expect(connC.state == .active)
    let replaceB = try #require(model.selectedServer?.connections.first(where: { $0.badge == "B" }))
    #expect(replaceB.routeLabel == "Direct · TCP")
  }

  @Test("Fresh and stale evidence, selection preservation across graph/list, Back, Centre, and removal")
  func staleEvidenceNavigationAndRemoval() async throws {
    let core = FakeCore(.networkMap)
    let model = NetworkMapModel(device: core, focusRemote: "Studio")
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.selectedConnection?.badge == "A" }

    // Stale wake withdraws backup readiness immediately.
    core.triggerNetworkMapWake()
    try await waitUntil { model.snapshot?.freshness == .refreshing }
    #expect(model.snapshot?.freshnessBanner != nil)
    #expect(model.selectedConnection?.state == .stale)
    #expect(model.selectedConnection?.hasReadyBackup == false)

    // Fresh recovery restores live state.
    core.triggerNetworkMapFresh()
    try await waitUntil { model.snapshot?.freshness == .fresh }
    #expect(model.snapshot?.freshnessBanner == nil)
    #expect(model.selectedConnection?.hasReadyBackup == true)

    // Selection preserved across graph <-> list, Back, and Centre on this iPhone.
    let studioId = try #require(model.selectedServer?.id)
    let connAId = try #require(model.selectedConnection?.id)
    model.togglePresentationMode()
    #expect(model.presentationMode == .list)
    #expect(model.selection.machineId == studioId)
    #expect(model.selection.connectionId == connAId)

    let scratch = try #require(model.snapshot?.servers.first(where: { $0.name == "scratch" }))
    model.selectMachine(scratch.id)
    #expect(model.selectedServer?.name == "scratch")
    #expect(model.canGoBack)

    model.goBack()
    #expect(model.selectedServer?.name == "Studio")

    model.centreOnThisIPhone()
    #expect(model.selection.machineId == NetworkMapModel.phoneNodeId)
    #expect(model.selection.zoom == 1.0)
    #expect(model.selection.pan == .zero)
    #expect(model.sheetLevel == .collapsed)

    // Removing a selected server returns selection to this iPhone and prunes Back history.
    model.selectMachine(scratch.id)
    try await core.removeRemote(scratch.id)
    try await waitUntil { model.selection.machineId == NetworkMapModel.phoneNodeId }
    #expect(!model.history.contains(where: { $0.machineId == scratch.id }))
  }

  @Test("Core owns symbols, titles, edge styles, VoiceOver labels, and Reduce Motion animation")
  func coreOwnedMetadataAndReduceMotion() async throws {
    let core = FakeCore(.networkMap)
    var animatedUpdates = 0
    let model = NetworkMapModel(device: core, focusRemote: "Studio")
    let task = Task {
      await model.follow { update in
        animatedUpdates += 1
        update()
      }
    }
    defer { task.cancel() }

    try await waitUntil { model.selectedConnection?.badge == "A" }
    #expect(animatedUpdates >= 1)
    #expect(NetworkMapScreen.transitionAnimation(reduceMotion: true) == nil)
    #expect(NetworkMapScreen.transitionAnimation(reduceMotion: false) != nil)

    let snapshot = try #require(model.snapshot)
    #expect(snapshot.phone.accessibilityLabel.contains("This iPhone"))
    let laptop = try #require(snapshot.servers.first(where: { $0.name == "laptop" }))
    #expect(laptop.symbolName == "laptopcomputer")
    let studio = try #require(snapshot.servers.first(where: { $0.name == "Studio" }))
    #expect(studio.symbolName == "desktopcomputer")
    #expect(studio.defaultConnectionId == "conn-studio-a")

    let connA = try #require(model.selectedConnection)
    #expect(connA.inspectorTitle == "Studio · A")
    #expect(connA.accessibilityLabel.contains("Studio"))
    #expect(connA.accessibilityLabel.contains("connection A"))
    #expect(!connA.edgeDashed)
    #expect(!connA.edgeMuted)

    core.triggerNetworkMapReplacement()
    try await waitUntil { model.selectedConnection?.state == .ended }
    let endedA = try #require(model.selectedConnection)
    #expect(endedA.edgeDashed)
    #expect(endedA.edgeMuted)
    #expect(endedA.accessibilityLabel.contains("ended"))
  }

  private func waitUntil(
    timeout: Duration = .seconds(3),
    _ condition: @MainActor () -> Bool
  ) async throws {
    let deadline = ContinuousClock.now + timeout
    while !condition() {
      if ContinuousClock.now >= deadline {
        Issue.record("Timed out waiting for condition")
        return
      }
      try await Task.sleep(for: .milliseconds(20))
    }
  }
}
