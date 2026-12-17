import XCTest

/// End-to-end UI tests for expanding, panning, zooming, fitting, resetting, copying, and natively sharing Mermaid
/// diagrams from both Conversation and Turn work (issue #1216).
final class MermaidViewerTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launchMermaidSession() -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = [
      "--fake", "mermaid", "--forget-scene", "--open", "workstation-key/40", "--mermaid-status-stands", "3600",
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
  private func waitUntilGone(_ element: XCUIElement, looks: Int = 40) -> Bool {
    for _ in 0..<looks {
      if !element.exists { return true }
      RunLoop.current.run(until: Date().addingTimeInterval(0.25))
    }
    return !element.exists
  }

  @MainActor
  func testExpandPanZoomFitResetSourceToggleCopyAndShareCancellation() {
    let app = launchMermaidSession()

    let expandButton = app.buttons.matching(identifier: "mermaid.expand").firstMatch
    app.scrolled(to: expandButton).tap()

    let title = element("mermaid.viewer.title", in: app)
    XCTAssertTrue(title.waitForExistence(timeout: 5), "expanded viewer should open")
    XCTAssertTrue(title.label.contains("Flowchart"), title.label)

    let zoomLevel = element("mermaid.viewer.zoomLevel", in: app)
    let zoomIn = element("mermaid.viewer.zoomIn", in: app)
    let zoomOut = element("mermaid.viewer.zoomOut", in: app)
    let fitButton = element("mermaid.viewer.fit", in: app)
    let resetButton = element("mermaid.viewer.reset", in: app)
    let canvas = element("mermaid.viewer.canvas", in: app)

    XCTAssertTrue(zoomLevel.waitForExistence(timeout: 5))
    XCTAssertTrue(canvas.exists)

    // Reset sets native 100%, zoom in increases percentage, zoom out decreases, and fit restores fitted scale.
    resetButton.tap()
    XCTAssertEqual(zoomLevel.label, "100%")

    zoomIn.tap()
    XCTAssertNotEqual(zoomLevel.label, "100%", "Zoom in should increase scale")
    let zoomedInLabel = zoomLevel.label

    zoomOut.tap()
    XCTAssertEqual(zoomLevel.label, "100%", "Zoom out should return to 100% after one step from \(zoomedInLabel)")

    // Pan drag moves the diagram offset; Fit snaps offset back to 0, 0.
    let beforePan = (canvas.value as? String) ?? ""
    XCTAssertTrue(beforePan.contains("offset 0, 0"), beforePan)
    let start = canvas.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
    let end = canvas.coordinate(withNormalizedOffset: CGVector(dx: 0.25, dy: 0.35))
    start.press(forDuration: 0.05, thenDragTo: end)
    let afterPan = (canvas.value as? String) ?? ""
    XCTAssertFalse(afterPan.contains("offset 0, 0"), "dragging canvas should pan offset: \(afterPan)")

    fitButton.tap()
    let afterFit = (canvas.value as? String) ?? ""
    XCTAssertTrue(afterFit.contains("offset 0, 0"), "Fit should re-center offset: \(afterFit)")

    // Toggle to source and back to diagram inside the viewer.
    let toggleButton = element("mermaid.viewer.toggle", in: app)
    XCTAssertTrue(toggleButton.exists)
    toggleButton.tap()
    XCTAssertTrue(element("mermaid.viewer.source", in: app).waitForExistence(timeout: 5))
    toggleButton.tap()
    XCTAssertTrue(canvas.waitForExistence(timeout: 5))

    // Copy source, image, and Markdown via viewer actions menu (status stays pinned via `--mermaid-status-stands`).
    let actionsMenu = element("mermaid.viewer.actions", in: app)
    let statusQuery = elements("mermaid.viewer.status", in: app)
    actionsMenu.tap()
    let copySource = app.buttons["Copy source"]
    XCTAssertTrue(copySource.waitForExistence(timeout: 5))
    copySource.tap()
    XCTAssertTrue(statusQuery.waitForOne(NSPredicate(format: "label == %@", "Copied source")))

    actionsMenu.tap()
    let copyImage = app.buttons["Copy image"]
    XCTAssertTrue(copyImage.waitForExistence(timeout: 5))
    copyImage.tap()
    XCTAssertTrue(statusQuery.waitForOne(NSPredicate(format: "label == %@", "Copied image")))

    actionsMenu.tap()
    let copyMarkdown = app.buttons["Copy Markdown"]
    XCTAssertTrue(copyMarkdown.waitForExistence(timeout: 5))
    copyMarkdown.tap()
    XCTAssertTrue(statusQuery.waitForOne(NSPredicate(format: "label == %@", "Copied Markdown")))

    // Share as SVG opens the native iOS share sheet naming the SVG file and cancelling keeps the viewer open.
    actionsMenu.tap()
    let shareSVG = app.buttons["Share as SVG"]
    XCTAssertTrue(shareSVG.waitForExistence(timeout: 5))
    shareSVG.tap()
    dismissShareSheet(in: app, expectedFilename: "request-flow.svg")
    XCTAssertTrue(title.waitForExistence(timeout: 5), "cancelling SVG share should keep the viewer open")

    // Share as PNG opens the native iOS share sheet naming the PNG file and cancelling keeps the viewer open.
    actionsMenu.tap()
    let sharePNG = app.buttons["Share as PNG"]
    XCTAssertTrue(sharePNG.waitForExistence(timeout: 5))
    sharePNG.tap()
    dismissShareSheet(in: app, expectedFilename: "request-flow.png")
    XCTAssertTrue(title.waitForExistence(timeout: 5), "cancelling PNG share should keep the viewer open")

    // Return to the originating message.
    let closeButton = element("mermaid.viewer.close", in: app)
    XCTAssertTrue(closeButton.exists)
    closeButton.tap()
    XCTAssertTrue(expandButton.waitForExistence(timeout: 5), "returning from viewer should reveal the message")
  }

  @MainActor
  func testExpandMermaidDiagramFromTurnWork() {
    let app = launchMermaidSession()

    let turnCard = elements("session.turn", in: app).firstMatch
    app.scrolled(to: turnCard).tap()

    let workExpand = app.buttons.matching(identifier: "mermaid.expand").firstMatch
    app.scrolled(to: workExpand).tap()

    let title = element("mermaid.viewer.title", in: app)
    XCTAssertTrue(title.waitForExistence(timeout: 5))
    XCTAssertTrue(title.label.contains("State diagram"), title.label)

    element("mermaid.viewer.close", in: app).tap()
    XCTAssertTrue(workExpand.waitForExistence(timeout: 5))
  }

  @MainActor
  private func dismissShareSheet(
    in app: XCUIApplication, expectedFilename: String, file: StaticString = #filePath, line: UInt = #line
  ) {
    let activityView = app.otherElements["ActivityListView"]
    XCTAssertTrue(
      activityView.waitForExistence(timeout: 10), "native share sheet should appear", file: file, line: line)
    let filenameShown = activityView.descendants(matching: .any).waitForOne(
      NSPredicate(format: "label CONTAINS[c] %@ OR value CONTAINS[c] %@", expectedFilename, expectedFilename))
    XCTAssertTrue(
      filenameShown,
      "native share sheet should display filename \(expectedFilename); hierarchy: \(activityView.debugDescription)",
      file: file, line: line)
    let closeButton = app.navigationBars.buttons["Close"].firstMatch
    let cancelButton = app.buttons["Close"].firstMatch
    if closeButton.waitForExistence(timeout: 3) {
      closeButton.tap()
    } else if cancelButton.exists {
      cancelButton.tap()
    } else {
      activityView.swipeDown()
    }
    XCTAssertTrue(waitUntilGone(activityView), "native share sheet should dismiss", file: file, line: line)
  }
}
