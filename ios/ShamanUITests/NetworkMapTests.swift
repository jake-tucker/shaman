import XCTest
import notify

/// Phone-centred network map flows over `FakeCore(.networkMap)`:
/// - entry from Servers & device (centred on this iPhone) and from a paired server's details (focused on Studio);
/// - idle outgoing pairings and concurrent connections with progressive collapsed, half-height, and expanded sheet;
/// - backup promotion keeping A selected while B stays direct, and replacement keeping ended A separate from C;
/// - selection preserved across graph and accessible list, Back and Centre on this iPhone;
/// - fresh and stale evidence and VoiceOver accessibility labels.
final class NetworkMapTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(_ scenario: String = "networkMap", _ arguments: [String] = []) -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", scenario, "--forget-scene", "--servers-and-device"] + arguments
    app.launch()
    XCTAssertTrue(app.navigationBars["Servers & device"].waitForExistence(timeout: 10))
    return app
  }

  @MainActor
  private func element(_ identifier: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any)[identifier]
  }

  @MainActor
  func testEnterFromServersAndDeviceAndNavigateGraphAndList() {
    let app = launched()

    let openMap = app.buttons["servers.networkMap"]
    XCTAssertTrue(openMap.waitForExistence(timeout: 10))
    openMap.tap()

    let title = element("map.title", in: app)
    XCTAssertTrue(title.waitForExistence(timeout: 10))
    XCTAssertEqual(title.label, "This iPhone")

    // Collapsed sheet shows phone summary without inventing one path.
    let summary = element("map.sheet.summary", in: app)
    XCTAssertTrue(summary.waitForExistence(timeout: 5))
    XCTAssertEqual(summary.label, "3 connected, 1 idle")

    // Raise sheet to half-height and select idle server `scratch`.
    let raise = app.buttons["map.raise"]
    XCTAssertTrue(raise.waitForExistence(timeout: 5))
    raise.tap()

    let scratchRow = app.buttons["map.related.scratch"]
    XCTAssertTrue(scratchRow.waitForExistence(timeout: 5))
    scratchRow.tap()
    XCTAssertTrue(waitForLabel(title, toRead: "scratch"))
    XCTAssertTrue(element("map.sheet.summary", in: app).label.contains("idle"))

    // Switch to accessible list: selection stays on `scratch`.
    let listToggle = app.buttons["map.list"]
    XCTAssertTrue(listToggle.waitForExistence(timeout: 5))
    listToggle.tap()
    let scratchListRow = app.buttons["map.list.server.scratch"]
    XCTAssertTrue(scratchListRow.waitForExistence(timeout: 5))
    XCTAssertTrue(scratchListRow.isSelected)

    // Use Back to return to This iPhone, then select Studio connection A from list.
    let back = app.buttons["map.back"]
    XCTAssertTrue(back.isEnabled)
    back.tap()
    XCTAssertTrue(waitForLabel(title, toRead: "This iPhone"))

    let studioConnA = app.buttons["map.list.conn.Studio.A"]
    XCTAssertTrue(studioConnA.waitForExistence(timeout: 5))
    studioConnA.tap()
    XCTAssertTrue(waitForLabel(title, toRead: "Studio · A"))

    // Switch back to Graph: Studio · A remains selected.
    listToggle.tap()
    XCTAssertEqual(title.label, "Studio · A")

    // Centre on this iPhone returns to phone at collapsed detent.
    let centre = app.buttons["map.centre"]
    centre.tap()
    XCTAssertTrue(waitForLabel(title, toRead: "This iPhone"))
  }

  @MainActor
  func testFocusFromPairedServerFollowsHandoffReplacementAndStaleEvidence() {
    let app = launched()

    // Open Studio details -> Show on network map.
    let details = app.buttons["server.Studio.details"]
    XCTAssertTrue(details.waitForExistence(timeout: 10))
    details.tap()

    let showOnMap = app.buttons["server.details.networkMap"]
    XCTAssertTrue(showOnMap.waitForExistence(timeout: 10))
    showOnMap.tap()

    let title = element("map.title", in: app)
    XCTAssertTrue(title.waitForExistence(timeout: 10))
    XCTAssertEqual(title.label, "Studio · A")

    // Connection cards A and B are shown in half-height sheet.
    let cardA = app.buttons["map.card.A"]
    let cardB = app.buttons["map.card.B"]
    XCTAssertTrue(cardA.waitForExistence(timeout: 5))
    XCTAssertTrue(cardB.waitForExistence(timeout: 5))
    XCTAssertTrue(cardA.label.contains("Direct · QUIC"))
    XCTAssertTrue(cardA.label.contains("Backup ready"))
    XCTAssertTrue(cardB.label.contains("Direct · TCP"))

    // Trigger live backup promotion (handoff): A stays selected, moves to Relay, backup removed, B stays Direct.
    notify_post("com.jaketucker.shaman.fake.mapHandoff")
    XCTAssertTrue(waitForLabel(cardA, containing: "Relay"))
    XCTAssertEqual(title.label, "Studio · A")
    XCTAssertTrue(cardA.label.contains("No backup"))
    XCTAssertTrue(cardB.label.contains("Direct · TCP"))

    // Trigger replacement: A ends and stays separate from replacement C; Inspect C jumps to C.
    notify_post("com.jaketucker.shaman.fake.mapReplace")
    XCTAssertTrue(waitForLabel(cardA, containing: "Replaced by C"))
    XCTAssertEqual(title.label, "Studio · A")
    let inspectC = app.buttons["map.card.A.replacement"]
    XCTAssertTrue(inspectC.waitForExistence(timeout: 5))
    inspectC.tap()
    XCTAssertTrue(waitForLabel(title, toRead: "Studio · C"))

    // Expand sheet to Large and check technical evidence.
    let raise = app.buttons["map.raise"]
    raise.tap()
    XCTAssertTrue(element("map.evidence.heading", in: app).waitForExistence(timeout: 5))
    XCTAssertTrue(element("map.evidence.primary", in: app).exists)
    XCTAssertTrue(element("map.evidence.access", in: app).exists)

    // Trigger wake (stale evidence) -> Refreshing banner appears, then Fresh restores it.
    notify_post("com.jaketucker.shaman.fake.mapWake")
    XCTAssertTrue(element("map.sheet.freshness", in: app).waitForExistence(timeout: 5))
    notify_post("com.jaketucker.shaman.fake.mapFresh")
    let goneExpectation = XCTNSPredicateExpectation(
      predicate: NSPredicate(format: "exists == false"),
      object: element("map.sheet.freshness", in: app))
    XCTAssertEqual(XCTWaiter.wait(for: [goneExpectation], timeout: 5), .completed)
  }

  @MainActor
  private func waitForLabel(_ element: XCUIElement, toRead expected: String, looks: Int = 20) -> Bool {
    for _ in 0..<looks {
      if element.exists && element.label == expected { return true }
      RunLoop.current.run(until: Date().addingTimeInterval(0.25))
    }
    return element.exists && element.label == expected
  }

  @MainActor
  private func waitForLabel(_ element: XCUIElement, containing substring: String, looks: Int = 20) -> Bool {
    for _ in 0..<looks {
      if element.exists && element.label.contains(substring) { return true }
      RunLoop.current.run(until: Date().addingTimeInterval(0.25))
    }
    return element.exists && element.label.contains(substring)
  }
}
