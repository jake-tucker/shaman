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

    // Retry recovers both the still and live interactive visual; switching the recovered unplaced visual (first in
    // transcript) to Show still reveals the truncated capture note.
    let recoveredShowStill = app.buttons.matching(identifier: "visual.showStill").firstMatch
    let retryGone = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: retryButton)
    XCTAssertEqual(
      XCTWaiter.wait(for: [retryGone], timeout: 8),
      .completed,
      "retrying unplaced visual should clear the failure state")
    app.scrolled(to: recoveredShowStill).tap()

    let truncatedNote = elements("visual.truncatedNote", in: app).firstMatch
    app.scrolled(to: truncatedNote)
    XCTAssertTrue(
      truncatedNote.exists,
      "switching recovered unplaced visual to still should show the truncated capture note")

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

    // Switch from live interactive view to still pan/zoom view to verify zoom/pan/fit/reset controls.
    let showStill = element("visual.viewer.showStill", in: app)
    XCTAssertTrue(showStill.waitForExistence(timeout: 5), "interactive viewer should offer Show still")
    showStill.tap()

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

    // Switch back to interactive before closing.
    let showInteractive = element("visual.viewer.showInteractive", in: app)
    XCTAssertTrue(showInteractive.waitForExistence(timeout: 5))
    showInteractive.tap()
    XCTAssertTrue(showStill.waitForExistence(timeout: 5))

    // Dismissing returns cleanly to the originating message.
    let closeButton = element("visual.viewer.close", in: app)
    XCTAssertTrue(closeButton.exists)
    closeButton.tap()
    XCTAssertTrue(placedExpand.waitForExistence(timeout: 5), "closing viewer should return to message")
  }

  @MainActor
  func testInteractiveVisualPreservesStateAcrossExpandAndResetsOnRestart() {
    let app = launchVisualSession()
    let conversation = element("session.conversation", in: app)

    let placedExpand = app.buttons.matching(
      NSPredicate(format: "identifier == %@ AND label CONTAINS %@", "visual.expand", "Gateway latency overview")
    ).firstMatch
    app.scrolled(to: placedExpand, over: conversation)

    // Interact directly inside the inline isolated WKWebView.
    let inlineIncrement = app.webViews.buttons["Increment counter"].firstMatch
    XCTAssertTrue(inlineIncrement.waitForExistence(timeout: 8), "interactive DOM button should mount inline")
    app.scrolled(to: inlineIncrement, over: conversation).tap()
    XCTAssertTrue(
      app.webViews.staticTexts["Count: 1"].firstMatch.waitForExistence(timeout: 5),
      "tapping inline control should update live DOM state")

    // Expand: exact same WKWebView instance must keep Count: 1 without resetting.
    app.scrolled(to: placedExpand, over: conversation).tap()
    XCTAssertTrue(
      app.webViews.staticTexts["Count: 1"].firstMatch.waitForExistence(timeout: 5),
      "expanded viewer must preserve inline JS state")

    // Increment again inside expanded viewer -> Count: 2.
    let expandedIncrement = app.webViews.buttons["Increment counter"].firstMatch
    XCTAssertTrue(expandedIncrement.waitForExistence(timeout: 5))
    expandedIncrement.tap()
    XCTAssertTrue(
      app.webViews.staticTexts["Count: 2"].firstMatch.waitForExistence(timeout: 5),
      "expanded interactive controls should work live")

    // Return to conversation: same WKWebView instance returns inline still showing Count: 2.
    element("visual.viewer.close", in: app).tap()
    XCTAssertTrue(
      app.webViews.staticTexts["Count: 2"].firstMatch.waitForExistence(timeout: 5),
      "returning to conversation must keep expanded JS state")

    // Expand again and tap Restart -> resets Count back to 0.
    app.scrolled(to: placedExpand, over: conversation).tap()
    let restart = element("visual.viewer.restart", in: app)
    XCTAssertTrue(restart.waitForExistence(timeout: 5))
    restart.tap()
    XCTAssertTrue(
      app.webViews.staticTexts["Count: 0"].firstMatch.waitForExistence(timeout: 8),
      "Restart should reset interactive visual state to initial")

    element("visual.viewer.close", in: app).tap()
    XCTAssertTrue(placedExpand.waitForExistence(timeout: 5))
  }

  @MainActor
  private func openDeviceSheet(_ app: XCUIApplication) {
    let servers = app.buttons["home.servers"]
    XCTAssertTrue(servers.waitForExistence(timeout: 10))
    servers.tap()
    XCTAssertTrue(app.navigationBars["Servers & device"].waitForExistence(timeout: 10))
  }

  @MainActor
  private func closeDeviceSheet(_ app: XCUIApplication) {
    let bar = app.navigationBars["Servers & device"]
    bar.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
      .press(
        forDuration: 0.1,
        thenDragTo: app.point(across: 0.5, down: 0.98),
        withVelocity: .fast,
        thenHoldForDuration: 0)
    let expectation = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: bar)
    XCTAssertEqual(XCTWaiter.wait(for: [expectation], timeout: 10), .completed, "Servers & device sheet should close")
  }

  @MainActor
  func testVisualDisplaySettingSwitchesBetweenInteractiveOnDemandAndStatic() {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", "visuals", "--forget-scene"]
    app.launch()

    // Open Servers & device sheet and switch visual display to On demand.
    openDeviceSheet(app)
    let onDemand = element("device.visualDisplay.onDemand", in: app)
    app.scrolled(to: onDemand).tap()
    closeDeviceSheet(app)

    // Open the visuals session: On-demand shows Load interactive until explicitly activated.
    let sessionRow = app.staticTexts["Inspect gateway latency visuals"].firstMatch
    XCTAssertTrue(sessionRow.waitForExistence(timeout: 5))
    sessionRow.tap()

    let loadInteractive = app.buttons.matching(identifier: "visual.loadInteractive").firstMatch
    app.scrolled(to: loadInteractive)
    XCTAssertTrue(loadInteractive.exists, "On-demand mode should show Load interactive control")
    loadInteractive.tap()

    XCTAssertTrue(
      app.webViews.buttons["Increment counter"].firstMatch.waitForExistence(timeout: 8),
      "tapping Load interactive should mount the live isolated visual")

    // Return to listing, switch visual display to Static, and confirm no interactive controls or live web views mount.
    XCTAssertTrue(app.back.waitForExistence(timeout: 5))
    app.back.tap()
    openDeviceSheet(app)
    let staticOption = element("device.visualDisplay.static", in: app)
    app.scrolled(to: staticOption).tap()
    closeDeviceSheet(app)

    XCTAssertTrue(sessionRow.waitForExistence(timeout: 5))
    sessionRow.tap()

    let placedTitle = elements("visual.title", in: app).matching(
      NSPredicate(format: "label == %@", "Gateway latency overview")
    ).firstMatch
    app.scrolled(to: placedTitle)
    XCTAssertTrue(placedTitle.exists)
    XCTAssertFalse(app.buttons.matching(identifier: "visual.loadInteractive").firstMatch.exists)
    XCTAssertEqual(
      app.webViews.count, 0, "Static mode must keep visuals on still + description without mounting WKWebView")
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
