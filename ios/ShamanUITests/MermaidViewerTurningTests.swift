import XCTest

/// Verifies the expanded Mermaid viewer stays mounted, adapts layout and zoom across portrait <-> landscape rotation,
/// and returns cleanly to the originating message (issue #1216).
final class MermaidViewerTurningTests: TurningTestCase {
  @MainActor
  func testViewerSurvivesRotationAndReturnsToMessage() {
    let app = launched("mermaid", ["--open", "workstation-key/40", "--mermaid-status-stands", "3600"])

    let expand = app.buttons.matching(identifier: "mermaid.expand").firstMatch
    app.scrolled(to: expand).tap()

    let title = app.descendants(matching: .any)["mermaid.viewer.title"]
    let zoomLevel = app.descendants(matching: .any)["mermaid.viewer.zoomLevel"]
    let zoomIn = app.descendants(matching: .any)["mermaid.viewer.zoomIn"]
    let close = app.descendants(matching: .any)["mermaid.viewer.close"]
    XCTAssertTrue(title.waitForExistence(timeout: 5))
    XCTAssertTrue(zoomLevel.waitForExistence(timeout: 5))

    // Rotate portrait -> landscape while viewer is open and fitted.
    turn(.landscapeLeft, app)
    XCTAssertTrue(title.waitForExistence(timeout: 5), "viewer should stay open after rotating to landscape")
    XCTAssertTrue(zoomIn.waitForExistence(timeout: 5))

    // Zoom in while in landscape, then rotate back to portrait; zoom should hold.
    let beforeZoom = zoomLevel.label
    zoomIn.tap()
    let zoomedLabel = zoomLevel.label
    XCTAssertNotEqual(zoomedLabel, beforeZoom)

    turn(.portrait, app)
    XCTAssertTrue(title.waitForExistence(timeout: 5), "viewer should stay open after rotating back to portrait")
    XCTAssertEqual(zoomLevel.label, zoomedLabel, "manual zoom should be preserved across rotation")

    // Return to the originating message in portrait.
    close.tap()
    XCTAssertTrue(expand.waitForExistence(timeout: 5), "returning from viewer should show the originating diagram")
  }
}
