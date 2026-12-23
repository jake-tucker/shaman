import CoreGraphics
import ShamanCore
import Testing

@testable import ShamanUI

@Suite("NetworkMapModel")
@MainActor
struct NetworkMapTests {
  @Test("Phone-centred and server-focused entries keep the landing and sessions unchanged")
  func entryPointsLeaveTheLandingAndSessionsUnchanged() async throws {
    let core = FakeCore(.networkMap)
    let window = core.window() as! FakeWindow
    let initialOrigin = window.landingOriginNow()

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

    // The landing and open sessions remain completely unchanged.
    #expect(window.landingOriginNow() == initialOrigin)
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

  @Test("Measurements, on-demand sensitive reveal, auto-release, and strictly redacted diagnostics")
  func measurementsRevealAutoReleaseAndRedactedDiagnostics() async throws {
    let core = FakeCore(.networkMap)
    let model = NetworkMapModel(device: core, focusRemote: "Studio")
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.selectedConnection?.badge == "A" }
    // Passive opening starts zero connectivity checks.
    #expect(core.connectivityCheckCount.load(ordering: .relaxed) == 0)

    let studio = try #require(model.selectedServer)
    let connA = try #require(model.selectedConnection)
    #expect(connA.primaryLatencyLabel.contains("14 ms"))
    #expect(connA.primaryLossLabel.contains("0.0%"))
    #expect(connA.trafficRateLabel.contains("KiB/s"))

    // Offered ways are redacted categories by default (no raw IP/hostname/interface).
    #expect(!studio.offeredWaysSummary.contains("192.168"))
    #expect(!studio.offeredWaysSummary.contains("en0"))
    #expect(model.revealedDetails == nil)

    // TCP connection B reports unsupported latency/loss honestly; laptop shows historical age & <100 packets.
    let connB = try #require(studio.connections.first(where: { $0.badge == "B" }))
    #expect(connB.primaryLatencyLabel == "Unavailable")
    #expect(connB.primaryLossLabel == "Unavailable")
    let laptop = try #require(model.snapshot?.servers.first(where: { $0.name == "laptop" }))
    #expect(laptop.connections.first?.primaryLatencyLabel.contains("last measured 42s ago") == true)
    #expect(laptop.connections.first?.primaryLossLabel == "Insufficient traffic")
    let homelab = try #require(model.snapshot?.servers.first(where: { $0.name == "homelab" }))
    #expect(homelab.connections.first?.primaryLatencyLabel == "Awaiting measurement")

    // Reveal sensitive details on demand.
    model.raiseSheet()
    model.revealDetails()
    let revealed = try #require(model.revealedDetails)
    #expect(!revealed.offeredWays.isEmpty)
    #expect(revealed.discoveryInterfaces.contains(where: { $0.contains("en0") }))

    // Copy diagnostics even while revealed: strictly redacted allowlist only.
    let diagnostics = model.copyDiagnostics()
    #expect(model.copiedDiagnostics)
    #expect(diagnostics.contains("14 ms"))
    #expect(diagnostics.contains("0.0%"))
    #expect(diagnostics.contains("connection-1"))
    #expect(!diagnostics.contains("en0"))
    #expect(!diagnostics.contains("Studio"))
    #expect(!diagnostics.contains(studio.id))
    for rawWay in revealed.offeredWays {
      #expect(!diagnostics.contains(rawWay))
    }

    // Auto-release on lowering sheet and on selection change.
    model.lowerSheet()
    #expect(model.revealedDetails == nil)

    model.raiseSheet()
    model.revealDetails()
    #expect(model.revealedDetails != nil)
    model.selectMachine(laptop.id)
    #expect(model.revealedDetails == nil)

    // Auto-release on wake.
    model.raiseSheet()
    model.revealDetails()
    #expect(model.revealedDetails != nil)
    core.triggerNetworkMapWake()
    try await waitUntil { model.snapshot?.freshness == .refreshing }
    #expect(model.revealedDetails == nil)
  }

  @Test("Bonjour grouping, relay coexistence, confirmed denial with Settings, wake rejection, and outgoing checks")
  func bonjourGroupingDenialWakeAndExplicitChecks() async throws {
    let core = FakeCore(.networkMap)
    let model = NetworkMapModel(device: core, focusRemote: "Studio")
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.snapshot?.discoveryGroups.count == 2 }
    let wifi = try #require(model.snapshot?.discoveryGroups.first(where: { $0.title == "Wi-Fi" }))
    #expect(wifi.observerLabel == "Observed by this iPhone")
    #expect(wifi.limitsNote.contains("relay"))
    #expect(wifi.limitsNote.contains("Tailscale"))
    #expect(!wifi.title.contains("en0"))

    // After handoff, Studio remains in the Wi-Fi Bonjour group while actively using a relay.
    core.triggerNetworkMapHandoff()
    try await waitUntil {
      model.snapshot?.discoveryGroups
        .first(where: { $0.title == "Wi-Fi" })?
        .members.first(where: { $0.serverName == "Studio" })?.usesRelay == true
    }

    // Select the Wi-Fi discovery group, then deny local network access.
    model.selectDiscoveryGroup(wifi.id)
    #expect(model.selectedDiscoveryGroup?.title == "Wi-Fi")

    core.triggerNetworkMapLocalNetworkDenied()
    try await waitUntil { model.snapshot?.discoveryStanding == .denied }
    #expect(model.snapshot?.discoveryGroups.isEmpty == true)
    #expect(model.snapshot?.discoveryBanner?.title == "Local network access denied")
    #expect(model.snapshot?.discoveryBanner?.settingsLabel == "Open Settings")
    // Withdrawn group clears selection back to This iPhone and prunes Back history.
    #expect(model.selectedDiscoveryGroup == nil)
    #expect(model.selection.machineId == NetworkMapModel.phoneNodeId)
    #expect(!model.history.contains(where: { $0.discoveryGroupId == wifi.id }))
    // Independently known relay connection on Studio remains active and intact.
    let studioAfterDenial = try #require(model.snapshot?.servers.first(where: { $0.name == "Studio" }))
    #expect(studioAfterDenial.connections.first(where: { $0.badge == "A" })?.state == .active)

    // Restore local network access, then wake rejects old discoveries.
    core.triggerNetworkMapLocalNetworkAllowed()
    try await waitUntil { model.snapshot?.discoveryGroups.count == 2 }
    core.triggerNetworkMapWake()
    try await waitUntil { model.snapshot?.freshness == .refreshing }
    #expect(model.snapshot?.discoveryGroups.isEmpty == true)

    // Explicit connectivity check on idle outgoing pairing `scratch` keeps it idle.
    core.triggerNetworkMapFresh()
    try await waitUntil { model.snapshot?.freshness == .fresh }
    let scratch = try #require(model.snapshot?.servers.first(where: { $0.name == "scratch" }))
    #expect(scratch.canCheckConnectivity)
    #expect(scratch.standing == .idle)
    await model.checkConnectivity(scratch)
    try await waitUntil {
      model.snapshot?.servers.first(where: { $0.name == "scratch" })?
        .checkStandingLabel.contains("Reachable") == true
    }
    let checkedScratch = try #require(model.snapshot?.servers.first(where: { $0.name == "scratch" }))
    #expect(checkedScratch.standing == .idle)
    #expect(checkedScratch.connections.isEmpty)
    #expect(checkedScratch.checkStandingLabel.contains("does not establish a live path"))
  }

  @Test("Bonjour graph regions never enclose This iPhone or non-member servers even for opposite-corner members")
  func bonjourRegionGeometryNeverEnclosesNonMembers() throws {
    let projector = NetworkMapProjectorHandle()
    let servers = [
      NetworkMapServerObservation(
        fingerprint: "fp-0", name: "Studio", accessLabel: "Full", accessPaused: false, unreachable: false,
        needsUpdateNote: nil, offeredWays: [], attempts: [], isChecking: false, lastCheckOutcome: nil,
        lastCheckAgeMs: nil, diagnosticNote: nil),
      NetworkMapServerObservation(
        fingerprint: "fp-1", name: "laptop", accessLabel: "Full", accessPaused: false, unreachable: false,
        needsUpdateNote: nil, offeredWays: [], attempts: [], isChecking: false, lastCheckOutcome: nil,
        lastCheckAgeMs: nil, diagnosticNote: nil),
      NetworkMapServerObservation(
        fingerprint: "fp-2", name: "homelab", accessLabel: "Full", accessPaused: false, unreachable: false,
        needsUpdateNote: nil, offeredWays: [], attempts: [], isChecking: false, lastCheckOutcome: nil,
        lastCheckAgeMs: nil, diagnosticNote: nil),
      NetworkMapServerObservation(
        fingerprint: "fp-3", name: "scratch", accessLabel: "Full", accessPaused: false, unreachable: false,
        needsUpdateNote: nil, offeredWays: [], attempts: [], isChecking: false, lastCheckOutcome: nil,
        lastCheckAgeMs: nil, diagnosticNote: nil),
    ]
    let discovery = NetworkMapDiscoveryObservation(
      standing: .active,
      browseGeneration: 1,
      groups: [
        // Opposite corners (indices 0 and 3): must NOT merge across This iPhone or non-members 1 & 2.
        NetworkMapDiscoveryGroupInput(
          interfaceIndex: 4,
          interfaceName: "en0",
          interfaceDescription: "Wi-Fi",
          browseGeneration: 1,
          freshestAgeMs: 2_000,
          members: [
            NetworkMapDiscoveryMemberInput(fingerprint: "fp-0", ageMs: 2_000),
            NetworkMapDiscoveryMemberInput(fingerprint: "fp-3", ageMs: 3_000),
          ]),
        // Adjacent bottom pair (indices 0 and 1): cleanly merges into one shared region without enclosing phone/2/3.
        NetworkMapDiscoveryGroupInput(
          interfaceIndex: 9,
          interfaceName: "en5",
          interfaceDescription: "Ethernet",
          browseGeneration: 1,
          freshestAgeMs: 2_000,
          members: [
            NetworkMapDiscoveryMemberInput(fingerprint: "fp-0", ageMs: 2_000),
            NetworkMapDiscoveryMemberInput(fingerprint: "fp-1", ageMs: 2_000),
          ]),
      ])
    let snapshot = projector.project(servers: servers, connections: [], discovery: discovery, freshness: .fresh)

    let phonePoint = CGPoint.zero
    let pos0 = NetworkMapLayout.serverPosition(index: 0, total: 4)
    let pos1 = NetworkMapLayout.serverPosition(index: 1, total: 4)
    let pos2 = NetworkMapLayout.serverPosition(index: 2, total: 4)
    let pos3 = NetworkMapLayout.serverPosition(index: 3, total: 4)

    let oppositeGroup = try #require(snapshot.discoveryGroups.first(where: { $0.title == "Wi-Fi" }))
    let oppositeRects = NetworkMapLayout.regionRects(for: oppositeGroup, in: snapshot)
    #expect(oppositeRects.count == 2)
    #expect(oppositeRects.contains(where: { $0.contains(pos0) }))
    #expect(oppositeRects.contains(where: { $0.contains(pos3) }))
    for rect in oppositeRects {
      #expect(!rect.contains(phonePoint))
      #expect(!rect.contains(pos1))
      #expect(!rect.contains(pos2))
    }

    let adjacentGroup = try #require(snapshot.discoveryGroups.first(where: { $0.title == "Ethernet" }))
    let adjacentRects = NetworkMapLayout.regionRects(for: adjacentGroup, in: snapshot)
    #expect(adjacentRects.count == 1)
    let merged = try #require(adjacentRects.first)
    #expect(merged.contains(pos0))
    #expect(merged.contains(pos1))
    #expect(!merged.contains(phonePoint))
    #expect(!merged.contains(pos2))
    #expect(!merged.contains(pos3))
  }

  @Test("Card status label is core-resolved and copying diagnostics on This iPhone is non-empty and redacted")
  func coreResolvedCardStatusAndPhoneDiagnosticsCopy() async throws {
    let core = FakeCore(.networkMap)
    let model = NetworkMapModel(device: core, focusRemote: nil)
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.snapshot != nil }
    let studio = try #require(model.snapshot?.servers.first(where: { $0.name == "Studio" }))
    let connA = try #require(studio.connections.first(where: { $0.badge == "A" }))
    let connB = try #require(studio.connections.first(where: { $0.badge == "B" }))
    #expect(connA.cardStatusLabel.contains("14 ms"))
    #expect(connB.cardStatusLabel == connB.workStateLabel)

    let phoneCopy = model.copyDiagnostics()
    #expect(!phoneCopy.isEmpty)
    #expect(phoneCopy.contains("Shaman network diagnostics (redacted)"))
  }

  @Test(
    "Authorised remote network reports coverage gaps, report-only machines, correlation, disagreement, and Tailscale reveal"
  )
  func authorisedRemoteNetworkCoverageDisagreementAndTailscaleReveal() async throws {
    let core = FakeCore(.authorisedNetwork)
    let model = NetworkMapModel(device: core, focusRemote: nil)
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.snapshot?.coverageSummary == "2 of 4 servers reporting" }
    let snapshot = try #require(model.snapshot)
    #expect(snapshot.coverage.count == 4)
    let homelabCov = try #require(snapshot.coverage.first(where: { $0.reporterName == "homelab" }))
    #expect(homelabCov.state == .reporterNeedsUpdate)
    #expect(homelabCov.statusLabel.contains("homelab"))
    #expect(!homelabCov.statusLabel.lowercased().contains("version"))
    #expect(!homelabCov.statusLabel.lowercased().contains("floor"))

    let scratchCov = try #require(snapshot.coverage.first(where: { $0.reporterName == "scratch" }))
    #expect(scratchCov.state == .accessRestricted)

    // Report-only machines (NAS and attic) are discovered without granting administration or session access.
    #expect(snapshot.remoteMachines.contains(where: { $0.name == "NAS" && $0.badge == "Discovered" }))
    #expect(snapshot.remoteMachines.contains(where: { $0.name == "attic" && $0.badge == "Discovered" }))
    let nas = try #require(snapshot.remoteMachines.first(where: { $0.name == "NAS" }))
    #expect(nas.noAccessNote.contains("No administration or session access"))

    // Reveal scoped remote connection details on Studio -> NAS: shows attributed desktop Tailscale observation.
    model.selectMachine(nas.id)
    let studioToNas = try #require(
      nas.relationships.first(where: { $0.sourceName == "Studio" && $0.targetName == "NAS" }))
    let conn = try #require(studioToNas.connections.first)
    let targetId = try #require(conn.detailTargetId)
    #expect(model.revealedRemoteDetails == nil)

    await model.revealRemoteDetails(targetId: targetId)
    let revealed = try #require(model.revealedRemoteDetails)
    #expect(revealed.status == .loaded)
    #expect(
      revealed.observations.contains(where: { obs in
        obs.kindLabel == "Tailscale observation"
          && obs.attribution == "Reported by Studio"
          && (obs.flowCarriageNote?.contains("Exact flow carriage is unknown") == true)
      }))

    // Redacted diagnostics for report-only machine never leak machine names or addresses.
    let redacted = model.copyDiagnostics()
    #expect(redacted.contains("Shaman network diagnostics (redacted)"))
    #expect(!redacted.contains("192.168.1.40"))
    #expect(!redacted.contains("100.64.0.12"))
    #expect(!redacted.contains("NAS"))

    // Disagreement exposes "Reports differ" with source ages while preserving local precedence on This iPhone -> Studio.
    core.triggerNetworkMapDisagreement()
    try await waitUntil {
      model.snapshot?.remoteRelationships.contains(where: { $0.hasDisagreement }) == true
    }
    let disagreeSnap = try #require(model.snapshot)
    let studioLaptopRel = try #require(
      disagreeSnap.remoteRelationships.first(where: { $0.sourceName == "Studio" && $0.targetName == "laptop" }))
    #expect(studioLaptopRel.hasDisagreement)
    #expect(studioLaptopRel.disagreementSummary?.contains("Reports differ") == true)
    #expect(studioLaptopRel.disagreementSummary?.contains("Studio") == true)
    #expect(studioLaptopRel.disagreementSummary?.contains("laptop") == true)

    let studioServer = try #require(disagreeSnap.servers.first(where: { $0.name == "Studio" }))
    let localStudioConn = try #require(studioServer.connections.first)
    #expect(localStudioConn.reconciliationBadge == "Reports differ")
    #expect(localStudioConn.reconciliationNote?.contains("this machine's observation") == true)

    // Stale reporting withdraws live claims without declaring local Studio disconnected.
    core.triggerNetworkMapStaleStudio()
    try await waitUntil {
      model.snapshot?.coverage.first(where: { $0.reporterName == "Studio" })?.stale == true
    }
    let staleSnap = try #require(model.snapshot)
    let staleStudioCov = try #require(staleSnap.coverage.first(where: { $0.reporterName == "Studio" }))
    #expect(staleStudioCov.staleNote?.contains("does not prove remote machines disconnected") == true)
    #expect(staleSnap.servers.first(where: { $0.name == "Studio" })?.standing == .connected)
  }

  @Test(
    "Revoking reporter while inspecting purges report-only machine from selection and Back history and rejects late detail replies"
  )
  func revokeMidInspectionPurgesReportOnlyMachineAndRejectsLateReply() async throws {
    let core = FakeCore(.authorisedNetwork)
    let model = NetworkMapModel(device: core, focusRemote: nil)
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.snapshot?.remoteMachines.contains(where: { $0.name == "attic" }) == true }
    let studio = try #require(model.snapshot?.servers.first(where: { $0.name == "Studio" }))
    let attic = try #require(model.snapshot?.remoteMachines.first(where: { $0.name == "attic" }))

    // Navigate This iPhone -> Studio -> attic so attic is selected and Studio is in history.
    model.selectMachine(studio.id)
    model.selectMachine(attic.id)
    #expect(model.selectedRemoteMachine?.name == "attic")

    // Start an in-flight detail reveal for Studio -> attic, then revoke Studio BEFORE the reply lands.
    let atticRel = try #require(attic.relationships.first)
    let targetId = try #require(atticRel.connections.first?.detailTargetId)
    core.holdNextRemoteDetailReply()
    let revealTask = Task { await model.revealRemoteDetails(targetId: targetId) }
    try await waitUntil { model.isLoadingRemoteDetails }

    // Revoke Studio mid-inspection.
    core.triggerNetworkMapRevokeStudio()
    try await waitUntil { model.selection.machineId == NetworkMapModel.phoneNodeId }

    // Now release the delayed detail reply and confirm it is rejected.
    core.releaseDelayedRemoteDetailReply()
    await revealTask.value

    #expect(model.revealedRemoteDetails == nil)
    #expect(model.selectedRemoteMachine == nil)
    #expect(!model.history.contains(where: { $0.machineId == attic.id }))
    // Independent local Studio evidence and laptop's report for NAS remain intact.
    #expect(model.snapshot?.servers.contains(where: { $0.name == "Studio" }) == true)
    #expect(model.snapshot?.remoteMachines.contains(where: { $0.name == "NAS" }) == true)
    #expect(model.snapshot?.remoteMachines.contains(where: { $0.name == "attic" }) == false)
  }

  @Test(
    "Background return with access withdrawal and network change preserves supported selection, purges revoked navigation, and moves VoiceOver focus"
  )
  func backgroundReturnWithRevocationPreservesSupportedAndPurgesRevoked() async throws {
    let core = FakeCore(.authorisedNetwork)
    let mapSupported = NetworkMapModel(device: core, focusRemote: nil)
    let mapRevoked = NetworkMapModel(device: core, focusRemote: nil)
    let taskSupported = Task { await mapSupported.follow() }
    let taskRevoked = Task { await mapRevoked.follow() }
    defer {
      taskSupported.cancel()
      taskRevoked.cancel()
    }

    try await waitUntil {
      mapSupported.snapshot?.remoteMachines.contains(where: { $0.name == "attic" }) == true
        && mapRevoked.snapshot?.remoteMachines.contains(where: { $0.name == "attic" }) == true
    }
    let studio = try #require(mapSupported.snapshot?.servers.first(where: { $0.name == "Studio" }))
    let attic = try #require(mapRevoked.snapshot?.remoteMachines.first(where: { $0.name == "attic" }))

    // Window A inspects paired server Studio with custom zoom/pan; Window B inspects Studio-only attic.
    mapSupported.selectMachine(studio.id)
    mapSupported.applyPan(CGSize(width: 28, height: -14))
    mapSupported.zoomIn()

    mapRevoked.selectMachine(studio.id)
    mapRevoked.selectMachine(attic.id)
    let focusBefore = mapRevoked.focusHeadingTick

    // Simulate backgrounding the last map, revoking Studio, switching to cellular + Low Data Mode, and returning.
    core.triggerNetworkMapBackgroundReturn()
    try await waitUntil {
      mapSupported.snapshot?.freshness == .refreshing && mapRevoked.selection.machineId == NetworkMapModel.phoneNodeId
    }

    // Both windows show Refreshing network and Low Data Mode banner.
    #expect(mapSupported.snapshot?.freshnessBanner?.contains("Refreshing network") == true)
    #expect(mapSupported.snapshot?.lowDataMode == true)
    #expect(mapSupported.snapshot?.lowDataBanner?.contains("Low Data Mode") == true)

    // Window A preserves independently supported Studio selection and in-memory zoom/pan.
    #expect(mapSupported.selectedServer?.name == "Studio")
    #expect(mapSupported.selection.pan == CGSize(width: 28, height: -14))
    #expect(mapSupported.selection.zoom > 1.0)

    // Window B purges revoked attic from selection and Back history, moves VoiceOver focus, and posts announcement.
    #expect(mapRevoked.selectedRemoteMachine == nil)
    #expect(mapRevoked.selection.machineId == NetworkMapModel.phoneNodeId)
    #expect(!mapRevoked.history.contains(where: { $0.machineId == attic.id }))
    #expect(mapRevoked.focusHeadingTick > focusBefore)
    #expect(mapRevoked.consumeAnnouncement()?.contains("Returned to This iPhone") == true)
  }

  @Test("Low Data Mode shows banner, keeps details deferred, and preserves live handoffs and withdrawals")
  func lowDataModePreservesHandoffsAndWithdrawalsAndDefersDetails() async throws {
    let core = FakeCore(.networkMap)
    let model = NetworkMapModel(device: core, focusRemote: "Studio")
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil { model.selectedConnection?.badge == "A" }
    #expect(model.snapshot?.lowDataMode == false)
    #expect(model.revealedDetails == nil)

    core.triggerNetworkMapLowDataMode(true)
    try await waitUntil { model.snapshot?.lowDataMode == true }
    #expect(model.snapshot?.lowDataBanner?.contains("Low Data Mode") == true)
    // Optional sensitive details remain deferred until explicitly requested.
    #expect(model.revealedDetails == nil)

    // Handoff still delivers immediately in Low Data Mode.
    core.triggerNetworkMapHandoff()
    try await waitUntil { model.selectedConnection?.routeLabel.contains("Relay") == true }
    #expect(model.selectedConnection?.badge == "A")
    #expect(model.selectedConnection?.hasReadyBackup == false)

    // Withdrawal (removing scratch) still delivers immediately in Low Data Mode.
    let scratch = try #require(model.snapshot?.servers.first(where: { $0.name == "scratch" }))
    try await core.removeRemote(scratch.id)
    try await waitUntil { model.snapshot?.servers.contains(where: { $0.name == "scratch" }) == false }
  }

  @Test("Crowded network layout avoids node collisions and keeps Bonjour regions disjoint from non-members")
  func crowdedLayoutAvoidsCollisionsAndEnclosesOnlyMembers() async throws {
    let core = FakeCore(.crowdedNetworkMap)
    let model = NetworkMapModel(device: core, focusRemote: nil)
    let task = Task { await model.follow() }
    defer { task.cancel() }

    try await waitUntil {
      model.snapshot?.servers.count == 8 && model.snapshot?.remoteMachines.count == 6
    }
    let snapshot = try #require(model.snapshot)
    #expect(NetworkMapLayout.canvasDimension(for: snapshot) >= 1000)

    // Collect every node center (phone + 8 servers + 6 report-only machines) and verify no two collide.
    var centers: [(String, CGPoint)] = [(snapshot.phone.id, .zero)]
    for srv in snapshot.servers {
      centers.append((srv.id, NetworkMapLayout.point(for: srv.id, in: snapshot)))
    }
    for remote in snapshot.remoteMachines {
      centers.append((remote.id, NetworkMapLayout.point(for: remote.id, in: snapshot)))
    }
    for i in 0..<centers.count {
      for j in (i + 1)..<centers.count {
        let dx = centers[i].1.x - centers[j].1.x
        let dy = centers[i].1.y - centers[j].1.y
        let distance = hypot(dx, dy)
        #expect(distance >= 95, "Nodes \(centers[i].0) and \(centers[j].0) collided at distance \(distance)")
      }
    }

    // Every Bonjour region encloses only its own members and never This iPhone or non-member servers.
    for group in snapshot.discoveryGroups {
      let memberSet = Set(group.memberIds)
      let rects = NetworkMapLayout.regionRects(for: group, in: snapshot)
      #expect(!rects.isEmpty)
      for rect in rects {
        #expect(!rect.contains(CGPoint.zero))
        for srv in snapshot.servers where !memberSet.contains(srv.id) {
          let pt = NetworkMapLayout.point(for: srv.id, in: snapshot)
          #expect(!rect.contains(pt))
        }
      }
    }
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
