import XCTest

/// End-to-end UI tests for reading published visual previews, accessible descriptions, retry recovery, touch expansion,
/// zoom/pan/fit/reset controls, and Turn work visuals on iOS (issue #1227).
final class VisualViewerTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launchVisualSession() -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = [
      "--fake", "visuals", "--forget-scene", "--open", "workstation-key/41",
    ]
    app.launch()
    return app
  }

  @MainActor
  private func element(_ identifier: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any)[identifier]
  }

  @MainActor
  private func elements(_ identifier: String, in app: XCUIApplication) -> XCUIElementQuery {
    app.descendants(matching: .any).matching(identifier: identifier)
  }

  @MainActor
  func testInlineVisualExpansionZoomPanFitResetAndRetryRecovery() {
    let app = launchVisualSession()

    // Placed inline visual loads with accessible title, description, and expandable still.
    let placedTitle = elements("visual.title", in: app).matching(
      NSPredicate(format: "label == %@", "Gateway latency overview")
    ).firstMatch
    app.scrolled(to: placedTitle)
    XCTAssertTrue(placedTitle.exists, "placed inline visual title should appear in transcript")

    let placedDescription = elements("visual.description", in: app).matching(
      NSPredicate(format: "label CONTAINS %@", "P95 request latency by region")
    ).firstMatch
    XCTAssertTrue(placedDescription.waitForExistence(timeout: 5), "visual description should be visible inline")

    // Unplaced visual starts with a transient failure while preserving its title and description, then recovers on retry.
    let retryButton = app.buttons.matching(identifier: "visual.retry").firstMatch
    app.scrolled(to: retryButton).tap()

    let truncatedNote = elements("visual.truncatedNote", in: app).firstMatch
    XCTAssertTrue(
      truncatedNote.waitForExistence(timeout: 5),
      "retrying unplaced visual should load its still and show the truncated capture note")

    // Expand the placed visual into the full-screen still viewer.
    let placedExpand = app.buttons.matching(
      NSPredicate(format: "identifier == %@ AND label CONTAINS %@", "visual.expand", "Gateway latency overview")
    ).firstMatch
    app.scrolled(to: placedExpand).tap()

    let viewerTitle = element("visual.viewer.title", in: app)
    XCTAssertTrue(viewerTitle.waitForExistence(timeout: 5), "full-screen visual viewer should open")
    XCTAssertEqual(viewerTitle.label, "Gateway latency overview")

    let viewerDescription = element("visual.viewer.description", in: app)
    XCTAssertTrue(viewerDescription.waitForExistence(timeout: 5), "viewer should display accessible description")
    XCTAssertTrue(viewerDescription.label.contains("P95 request latency by region"), viewerDescription.label)

    let zoomLevel = element("visual.viewer.zoomLevel", in: app)
    let zoomIn = element("visual.viewer.zoomIn", in: app)
    let zoomOut = element("visual.viewer.zoomOut", in: app)
    let fitButton = element("visual.viewer.fit", in: app)
    let resetButton = element("visual.viewer.reset", in: app)
    let canvas = element("visual.viewer.canvas", in: app)

    XCTAssertTrue(zoomLevel.waitForExistence(timeout: 5))
    XCTAssertTrue(canvas.exists)

    // Reset sets native 100%, zoom in increases percentage, zoom out returns to 100%.
    resetButton.tap()
    XCTAssertEqual(zoomLevel.label, "100%")

    zoomIn.tap()
    XCTAssertNotEqual(zoomLevel.label, "100%", "Zoom in should increase scale")

    zoomOut.tap()
    XCTAssertEqual(zoomLevel.label, "100%", "Zoom out should return to 100%")

    // Drag pans the still canvas; Fit re-centers offset back to centered (no offset suffix).
    let beforePan = (canvas.value as? String) ?? ""
    XCTAssertFalse(beforePan.contains("offset "), "canvas should start centered: \(beforePan)")
    let start = canvas.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
    let end = canvas.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.35))
    start.press(forDuration: 0.05, thenDragTo: end)
    let afterPan = (canvas.value as? String) ?? ""
    XCTAssertTrue(afterPan.contains("offset "), "dragging canvas should pan offset: \(afterPan)")

    fitButton.tap()
    let afterFit = (canvas.value as? String) ?? ""
    XCTAssertFalse(afterFit.contains("offset "), "Fit should re-center offset: \(afterFit)")

    // Dismissing returns cleanly to the originating message.
    let closeButton = element("visual.viewer.close", in: app)
    XCTAssertTrue(closeButton.exists)
    closeButton.tap()
    XCTAssertTrue(placedExpand.waitForExistence(timeout: 5), "closing viewer should return to message")
  }

  @MainActor
  func testExpandVisualFromTurnWork() {
    let app = launchVisualSession()

    let turnCard = elements("session.turn", in: app).firstMatch
    app.scrolled(to: turnCard).tap()

    let workExpand = app.buttons.matching(
      NSPredicate(format: "identifier == %@ AND label CONTAINS %@", "visual.expand", "Intermediate trace snapshot")
    ).firstMatch
    app.scrolled(to: workExpand).tap()

    let viewerTitle = element("visual.viewer.title", in: app)
    XCTAssertTrue(viewerTitle.waitForExistence(timeout: 5))
    XCTAssertEqual(viewerTitle.label, "Intermediate trace snapshot")

    element("visual.viewer.close", in: app).tap()
    XCTAssertTrue(workExpand.waitForExistence(timeout: 5))
  }
}
