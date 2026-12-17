import XCTest

/// Verifies the expanded published visual viewer stays mounted, adapts layout and zoom across portrait <-> landscape
/// rotation, keeps title and description readable, and returns cleanly to the originating message (issue #1227).
final class VisualViewerTurningTests: TurningTestCase {
  @MainActor
  func testVisualViewerSurvivesRotationAndReturnsToMessage() {
    let app = launched("visuals", ["--open", "workstation-key/41"])

    let expand = app.buttons.matching(
      NSPredicate(format: "identifier == %@ AND label CONTAINS %@", "visual.expand", "Gateway latency overview")
    ).firstMatch
    app.scrolled(to: expand).tap()

    let title = app.descendants(matching: .any)["visual.viewer.title"]
    let description = app.descendants(matching: .any)["visual.viewer.description"]
    let showStill = app.descendants(matching: .any)["visual.viewer.showStill"]
    let close = app.descendants(matching: .any)["visual.viewer.close"]
    XCTAssertTrue(title.waitForExistence(timeout: 5))
    XCTAssertTrue(description.waitForExistence(timeout: 5))
    XCTAssertTrue(showStill.waitForExistence(timeout: 5))

    // Mutate interactive DOM state before rotating; live state must survive portrait <-> landscape rotation.
    let increment = app.webViews.buttons["Increment counter"].firstMatch
    XCTAssertTrue(increment.waitForExistence(timeout: 8))
    increment.tap()
    XCTAssertTrue(app.webViews.staticTexts["Count: 1"].firstMatch.waitForExistence(timeout: 5))

    // Rotate portrait -> landscape while interactive viewer is open.
    turn(.landscapeLeft, app)
    XCTAssertTrue(title.waitForExistence(timeout: 5), "viewer should stay open after rotating to landscape")
    XCTAssertTrue(description.waitForExistence(timeout: 5), "description should remain visible in landscape")
    XCTAssertTrue(
      app.webViews.staticTexts["Count: 1"].firstMatch.waitForExistence(timeout: 5),
      "interactive JS state should survive rotation to landscape")

    // Switch to still viewer in landscape, zoom in, then rotate back to portrait; zoom should hold.
    showStill.tap()
    let zoomLevel = app.descendants(matching: .any)["visual.viewer.zoomLevel"]
    let zoomIn = app.descendants(matching: .any)["visual.viewer.zoomIn"]
    XCTAssertTrue(zoomLevel.waitForExistence(timeout: 5))
    XCTAssertTrue(zoomIn.waitForExistence(timeout: 5))

    let beforeZoom = zoomLevel.label
    zoomIn.tap()
    let zoomedLabel = zoomLevel.label
    XCTAssertNotEqual(zoomedLabel, beforeZoom)

    turn(.portrait, app)
    XCTAssertTrue(title.waitForExistence(timeout: 5), "viewer should stay open after rotating back to portrait")
    XCTAssertEqual(zoomLevel.label, zoomedLabel, "manual zoom should be preserved across rotation")

    // Return to the originating message in portrait.
    close.tap()
    XCTAssertTrue(expand.waitForExistence(timeout: 5), "returning from viewer should show the originating visual card")
  }
}
