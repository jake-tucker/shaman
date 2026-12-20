import XCTest
import notify

/// Phone-centred network map flows over `FakeCore(.networkMap)`:
/// - entry from Servers & device (centred on this iPhone) and from a paired server's details (focused on Studio);
/// - idle outgoing pairings and concurrent connections with progressive collapsed, half-height, and expanded sheet;
/// - backup promotion keeping A selected while B stays direct, and replacement keeping ended A visibly drawn on the
///   graph and separate from C;
/// - selection preserved across graph and accessible list, Back and Centre on this iPhone;
/// - fresh and stale evidence, VoiceOver accessibility labels, and Reduce Motion.
final class NetworkMapTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(_ scenario: String = "networkMap", _ arguments: [String] = []) -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", scenario, "--forget-scene", "--servers-and-device"] + arguments
    app.launch()
    XCTAssertTrue(app.navigationBars["Servers & device"].waitForExistence(timeout: 20))
    return app
  }

  @MainActor
  private func element(_ identifier: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any)[identifier]
  }

  @MainActor
  private func waitForLabel(_ identifier: String, equals expected: String, in app: XCUIApplication) -> Bool {
    app.descendants(matching: .any)
      .matching(identifier: identifier)
      .waitForOne(NSPredicate(format: "label == %@", expected))
  }

  @MainActor
  private func waitForLabel(_ identifier: String, containing substring: String, in app: XCUIApplication) -> Bool {
    app.descendants(matching: .any)
      .matching(identifier: identifier)
      .waitForOne(NSPredicate(format: "label CONTAINS %@", substring))
  }

  @MainActor
  func testEnterFromServersAndDeviceAndNavigateGraphAndList() {
    let app = launched()

    let openMap = app.buttons["servers.networkMap"]
    XCTAssertTrue(openMap.waitForExistence(timeout: 20))
    openMap.tap()

    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))

    // Verify VoiceOver labels on graph nodes.
    let phoneNode = app.buttons["map.node.phone"]
    XCTAssertTrue(phoneNode.waitForExistence(timeout: 20))
    XCTAssertTrue(phoneNode.label.contains("This iPhone"))
    XCTAssertTrue(phoneNode.label.contains("4 paired servers"))

    // Collapsed sheet shows phone summary without inventing one path.
    XCTAssertTrue(waitForLabel("map.sheet.summary", equals: "3 connected, 1 idle", in: app))

    // Raise sheet to half-height and select idle server `scratch`.
    let raise = app.buttons["map.raise"]
    XCTAssertTrue(raise.waitForExistence(timeout: 20))
    raise.tap()

    let scratchRow = app.buttons["map.related.scratch"]
    XCTAssertTrue(scratchRow.waitForExistence(timeout: 20))
    scratchRow.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "scratch", in: app))
    XCTAssertTrue(waitForLabel("map.sheet.summary", containing: "idle", in: app))

    // Switch to accessible list: scroll to `scratch` and confirm selection and VoiceOver label are preserved.
    let listToggle = app.buttons["map.list"]
    XCTAssertTrue(listToggle.waitForExistence(timeout: 20))
    listToggle.tap()
    let listView = app.collectionViews["map.list.view"]
    let scratchListRow = app.scrolled(to: app.buttons["map.list.server.scratch"], over: listView)
    XCTAssertTrue(scratchListRow.isSelected)
    XCTAssertTrue(scratchListRow.label.contains("scratch"))
    XCTAssertTrue(scratchListRow.label.contains("Idle"))

    // Use Back to return to This iPhone, then scroll to Studio connection A in the list.
    let back = app.buttons["map.back"]
    XCTAssertTrue(back.isEnabled)
    back.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))

    let studioConnA = app.scrolled(to: app.buttons["map.list.conn.Studio.A"], over: listView)
    XCTAssertTrue(studioConnA.label.contains("Studio"))
    XCTAssertTrue(studioConnA.label.contains("connection A"))
    studioConnA.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))

    // Switch back to Graph: Studio · A remains selected.
    listToggle.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))

    // Centre on this iPhone returns to phone at collapsed detent.
    let centre = app.buttons["map.centre"]
    centre.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))
  }

  @MainActor
  func testFocusFromPairedServerFollowsHandoffReplacementAndStaleEvidence() {
    let app = launched()

    // Open Studio details -> Show on network map.
    let details = app.buttons["server.Studio.details"]
    XCTAssertTrue(details.waitForExistence(timeout: 20))
    details.tap()

    let showOnMap = app.buttons["server.details.networkMap"]
    XCTAssertTrue(showOnMap.waitForExistence(timeout: 20))
    showOnMap.tap()

    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))

    // Connection cards A and B are shown in half-height sheet with core-owned VoiceOver labels.
    XCTAssertTrue(waitForLabel("map.card.A", containing: "Direct · QUIC", in: app))
    XCTAssertTrue(waitForLabel("map.card.A", containing: "Backup ready", in: app))
    XCTAssertTrue(waitForLabel("map.card.B", containing: "Direct · TCP", in: app))

    // Graph wire pills also carry full core-owned VoiceOver labels.
    XCTAssertTrue(waitForLabel("map.wire.Studio.A", containing: "Studio", in: app))
    XCTAssertTrue(waitForLabel("map.wire.Studio.B", containing: "Direct · TCP", in: app))

    // Trigger live backup promotion (handoff): A stays selected, moves to Relay, backup removed, B stays Direct.
    notify_post("com.jaketucker.shaman.fake.mapHandoff")
    XCTAssertTrue(waitForLabel("map.card.A", containing: "Relay", in: app))
    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))
    XCTAssertTrue(waitForLabel("map.card.A", containing: "No backup", in: app))
    XCTAssertTrue(waitForLabel("map.card.B", containing: "Direct · TCP", in: app))

    // Trigger replacement: ended A stays visibly drawn on the graph beside C and selected in the sheet.
    notify_post("com.jaketucker.shaman.fake.mapReplace")
    XCTAssertTrue(waitForLabel("map.card.A", containing: "Replaced by C", in: app))
    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))
    XCTAssertTrue(waitForLabel("map.wire.Studio.A", containing: "ended", in: app))
    XCTAssertTrue(waitForLabel("map.wire.Studio.C", containing: "connection C", in: app))

    let inspectC = app.buttons["map.card.A.replacement"]
    XCTAssertTrue(inspectC.waitForExistence(timeout: 20))
    inspectC.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · C", in: app))

    // Expand sheet to Large and check technical evidence.
    let raise = app.buttons["map.raise"]
    raise.tap()
    XCTAssertTrue(element("map.evidence.heading", in: app).waitForExistence(timeout: 20))
    XCTAssertTrue(element("map.evidence.primary", in: app).exists)
    XCTAssertTrue(element("map.evidence.access", in: app).exists)

    // Trigger wake (stale evidence) -> Refreshing banner appears, then Fresh restores it.
    notify_post("com.jaketucker.shaman.fake.mapWake")
    XCTAssertTrue(element("map.sheet.freshness", in: app).waitForExistence(timeout: 20))
    notify_post("com.jaketucker.shaman.fake.mapFresh")
    XCTAssertTrue(waitUntilGone(element("map.sheet.freshness", in: app)))
  }

  @MainActor
  private func waitUntilGone(_ element: XCUIElement, looks: Int = 40) -> Bool {
    for _ in 0..<looks {
      if !element.exists { return true }
      RunLoop.current.run(until: Date().addingTimeInterval(0.5))
    }
    return !element.exists
  }

  @MainActor
  func testHandoffWithReduceMotionEnabled() {
    let app = launched("networkMap", ["-UIAccessibilityIsReduceMotionEnabled", "1"])

    let details = app.buttons["server.Studio.details"]
    XCTAssertTrue(details.waitForExistence(timeout: 20))
    details.tap()
    let showOnMap = app.buttons["server.details.networkMap"]
    XCTAssertTrue(showOnMap.waitForExistence(timeout: 20))
    showOnMap.tap()

    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))
    notify_post("com.jaketucker.shaman.fake.mapHandoff")
    XCTAssertTrue(waitForLabel("map.card.A", containing: "Relay", in: app))
    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))
  }

  @MainActor
  func testInspectEvidenceRevealDiagnosticsBonjourDenialAndExplicitCheck() {
    let app = launched()

    let details = app.buttons["server.Studio.details"]
    XCTAssertTrue(details.waitForExistence(timeout: 20))
    details.tap()
    let showOnMap = app.buttons["server.details.networkMap"]
    XCTAssertTrue(showOnMap.waitForExistence(timeout: 20))
    showOnMap.tap()

    XCTAssertTrue(waitForLabel("map.title", equals: "Studio · A", in: app))

    // Expand sheet to Large to inspect measurements, redacted offered ways, sensitive reveal, and copy diagnostics.
    let raise = app.buttons["map.raise"]
    XCTAssertTrue(raise.waitForExistence(timeout: 20))
    raise.tap()

    XCTAssertTrue(element("map.evidence.latency", in: app).waitForExistence(timeout: 20))
    XCTAssertTrue(element("map.evidence.loss", in: app).exists)
    XCTAssertTrue(element("map.evidence.traffic", in: app).exists)
    XCTAssertTrue(element("map.evidence.offeredWays", in: app).exists)

    // Sensitive details are hidden until explicitly revealed on demand.
    XCTAssertFalse(element("map.evidence.revealedDetails", in: app).exists)
    let sheetScroll = app.scrollViews.firstMatch
    let toggleDetails = app.scrolled(to: app.buttons["map.evidence.toggleDetails"], over: sheetScroll)
    toggleDetails.tap()
    XCTAssertTrue(element("map.evidence.revealedDetails", in: app).waitForExistence(timeout: 20))

    // Copy redacted diagnostics while revealed.
    let copyButton = app.scrolled(to: app.buttons["map.evidence.copyDiagnostics"], over: sheetScroll)
    copyButton.tap()
    XCTAssertTrue(waitForLabel("map.evidence.copyDiagnostics", equals: "Copied diagnostics", in: app))

    // Lowering the sheet automatically releases revealed sensitive details.
    let lower = app.buttons["map.lower"]
    lower.tap()
    raise.tap()
    XCTAssertFalse(element("map.evidence.revealedDetails", in: app).exists)

    // Lower sheet to half and switch to List to inspect Bonjour discovery sections and denial.
    lower.tap()
    let listToggle = app.buttons["map.list"]
    listToggle.tap()
    let listView = app.collectionViews["map.list.view"]
    let wifiGroupRow = app.scrolled(to: app.buttons["map.list.group.lan:1:4"], over: listView)
    wifiGroupRow.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "Wi-Fi", in: app))
    XCTAssertTrue(element("map.group.observer", in: app).waitForExistence(timeout: 20))
    XCTAssertTrue(element("map.group.age", in: app).exists)
    XCTAssertTrue(element("map.group.limits", in: app).exists)

    // Trigger confirmed local network denial -> Settings banner appears, Bonjour groups withdraw, Studio remains.
    notify_post("com.jaketucker.shaman.fake.mapDenyLocalNetwork")
    XCTAssertTrue(app.buttons["map.discovery.openSettings"].waitForExistence(timeout: 20))
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))

    // Restore local network access, select idle `scratch`, and run an explicit connectivity check.
    notify_post("com.jaketucker.shaman.fake.mapAllowLocalNetwork")
    let scratchRow = app.scrolled(to: app.buttons["map.list.server.scratch"], over: listView)
    scratchRow.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "scratch", in: app))
    raise.tap()
    let checkButton = app.scrolled(to: app.buttons["map.evidence.checkConnectivity"], over: app.scrollViews.firstMatch)
    checkButton.tap()
    XCTAssertTrue(waitForLabel("map.evidence.checkStanding", containing: "Reachable", in: app))
  }

  @MainActor
  func testAuthorisedRemoteNetworkCoverageTailscaleRevealDisagreementAndRevocationPurge() {
    let app = launched("authorisedNetwork")

    let openMap = app.buttons["servers.networkMap"]
    XCTAssertTrue(openMap.waitForExistence(timeout: 20))
    openMap.tap()

    // Verify coverage pill and tap to inspect distinct paired server gaps.
    let coverage = app.buttons["map.coverage"]
    XCTAssertTrue(coverage.waitForExistence(timeout: 20))
    XCTAssertTrue(waitForLabel("map.coverage", containing: "2 of 4 servers reporting", in: app))
    coverage.tap()

    XCTAssertTrue(waitForLabel("map.coverage.summary", equals: "2 of 4 servers reporting", in: app))
    XCTAssertTrue(waitForLabel("map.coverage.row.homelab", containing: "homelab", in: app))
    XCTAssertTrue(waitForLabel("map.coverage.row.scratch", containing: "Access restricted", in: app))
    let done = app.buttons["map.coverage.done"]
    XCTAssertTrue(done.waitForExistence(timeout: 20))
    done.tap()

    // Switch to accessible list to inspect report-only machine NAS and reveal desktop Tailscale observation.
    let listToggle = app.buttons["map.list"]
    XCTAssertTrue(listToggle.waitForExistence(timeout: 20))
    listToggle.tap()
    let listView = app.collectionViews["map.list.view"]
    let nasRow = app.scrolled(to: app.buttons["map.list.remote.NAS"], over: listView)
    nasRow.tap()

    XCTAssertTrue(waitForLabel("map.title", equals: "NAS", in: app))
    XCTAssertTrue(element("map.remote.noAccess", in: app).waitForExistence(timeout: 20))

    let raise = app.buttons["map.raise"]
    raise.tap()
    let sheetScroll = app.scrollViews.firstMatch
    let revealRemote = app.scrolled(to: app.buttons["map.remote.toggleDetails.A"], over: sheetScroll)
    revealRemote.tap()
    XCTAssertTrue(element("map.remote.revealedDetails", in: app).waitForExistence(timeout: 20))
    let tailscaleObs = app.scrolled(
      to: element("map.remote.observation.Tailscale observation", in: app), over: sheetScroll)
    XCTAssertTrue(tailscaleObs.label.contains("Reported by Studio"))
    XCTAssertTrue(tailscaleObs.label.contains("Exact flow carriage is unknown"))

    // Trigger endpoint disagreement -> Reports differ appears.
    notify_post("com.jaketucker.shaman.fake.mapDisagree")
    let lower = app.buttons["map.lower"]
    lower.tap()
    _ = app.scrolled(to: app.buttons["map.list.rel.Studio.laptop"], over: listView)
    XCTAssertTrue(waitForLabel("map.list.rel.Studio.laptop", containing: "Reports differ", in: app))

    // Select attic (reported solely by Studio), then revoke Studio mid-inspection -> attic purged cleanly.
    let atticRow = app.scrolled(to: app.buttons["map.list.remote.attic"], over: listView)
    atticRow.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "attic", in: app))

    notify_post("com.jaketucker.shaman.fake.mapRevokeStudio")
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))

    // Verify attic is purged from Back history (Back goes to NAS, never attic) and Studio + NAS remain.
    let back = app.buttons["map.back"]
    XCTAssertTrue(back.isEnabled)
    back.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "NAS", in: app))
    XCTAssertFalse(app.buttons["map.list.remote.attic"].exists)
    let studioListRow = app.scrolled(to: app.buttons["map.list.server.Studio"], over: listView)
    XCTAssertTrue(studioListRow.exists)
    let nasListRow = app.scrolled(to: app.buttons["map.list.remote.NAS"], over: listView)
    XCTAssertTrue(nasListRow.exists)
  }

  @MainActor
  func testDynamicTypeLowDataModeBackgroundReturnAndCrowdedLayout() {
    // 1. Accessibility Dynamic Type (AX3) + Low Data Mode + Background return with access withdrawal.
    let app = launched(
      "authorisedNetwork",
      ["-UIPreferredContentSizeCategoryName", "UICTContentSizeCategoryAccessibilityExtraExtraExtraLarge"])

    let openMap = app.buttons["servers.networkMap"]
    XCTAssertTrue(openMap.waitForExistence(timeout: 20))
    openMap.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))

    // Switch to List and select Studio-only report machine `attic`.
    let listToggle = app.buttons["map.list"]
    XCTAssertTrue(listToggle.waitForExistence(timeout: 20))
    listToggle.tap()
    let listView = app.collectionViews["map.list.view"]
    let atticRow = app.scrolled(to: app.buttons["map.list.remote.attic"], over: listView)
    atticRow.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "attic", in: app))

    // Post background+revoke+cellular+Low Data Mode return: Refreshing network and Low Data Mode callouts show,
    // attic is purged cleanly, and focus returns to This iPhone.
    notify_post("com.jaketucker.shaman.fake.mapBackgroundReturn")
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: app))
    XCTAssertTrue(element("map.sheet.freshness", in: app).waitForExistence(timeout: 20))
    XCTAssertTrue(element("map.sheet.lowData", in: app).waitForExistence(timeout: 20))

    // 2. Crowded layout (8 paired servers + 6 report-only machines) stays navigable in graph and list with zoom controls.
    let crowdedApp = launched("crowdedNetworkMap")
    let crowdedOpen = crowdedApp.buttons["servers.networkMap"]
    XCTAssertTrue(crowdedOpen.waitForExistence(timeout: 20))
    crowdedOpen.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "This iPhone", in: crowdedApp))

    // Exercise zoom out/in buttons and sheet raise/lower without gesture conflict.
    let zoomOut = crowdedApp.buttons["map.zoomOut"]
    XCTAssertTrue(zoomOut.waitForExistence(timeout: 20))
    zoomOut.tap()
    let zoomIn = crowdedApp.buttons["map.zoomIn"]
    zoomIn.tap()
    let raise = crowdedApp.buttons["map.raise"]
    raise.tap()
    let lower = crowdedApp.buttons["map.lower"]
    lower.tap()

    // Switch to List and scroll to the 8th paired server and 6th report-only machine.
    let crowdedListToggle = crowdedApp.buttons["map.list"]
    crowdedListToggle.tap()
    let crowdedListView = crowdedApp.collectionViews["map.list.view"]
    let benchRow = crowdedApp.scrolled(to: crowdedApp.buttons["map.list.server.bench"], over: crowdedListView)
    benchRow.tap()
    XCTAssertTrue(waitForLabel("map.title", containing: "bench", in: crowdedApp))

    let mirrorRow = crowdedApp.scrolled(to: crowdedApp.buttons["map.list.remote.mirror"], over: crowdedListView)
    mirrorRow.tap()
    XCTAssertTrue(waitForLabel("map.title", equals: "mirror", in: crowdedApp))
  }
}
