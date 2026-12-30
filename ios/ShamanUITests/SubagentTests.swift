import XCTest

/// A Session's Subagents over the fake: a Subagent's row among a Turn's work pushes its own Session, to any depth, with
/// no composer; the button in the bar wears how many work, and opens the tree as a sheet that switches between its
/// Sessions; and a working Subagent is stopped from its bar or by a swipe in the tree, wherever it can be stopped alone.
final class SubagentTests: XCTestCase {
  /// The Session in `paired` whose Agent only waits on the Subagents it delegated to.
  private let delegating = "workstation-key/12"

  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(_ scenario: String = "paired", opening session: String) -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", scenario, "--open", session]
    app.launch()
    return app
  }

  @MainActor
  private func elements(_ identifier: String, in app: XCUIApplication) -> XCUIElementQuery {
    app.descendants(matching: .any).matching(identifier: identifier)
  }

  /// The element `identifier` names whose label holds `text`.
  @MainActor
  private func element(_ identifier: String, holding text: String, in app: XCUIApplication) -> XCUIElement {
    elements(identifier, in: app).matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
  }

  @MainActor
  private func title(_ app: XCUIApplication) -> String {
    app.staticTexts["session.title"].label
  }

  /// Waits until the open Session's Title reads `expected`.
  @MainActor
  private func titled(_ expected: String, in app: XCUIApplication) {
    let title = app.staticTexts.matching(identifier: "session.title")
      .matching(NSPredicate(format: "label == %@", expected)).firstMatch
    XCTAssertTrue(title.waitForExistence(timeout: 10), "the Session titled \(expected) shows")
  }

  /// The cell of the tree's sheet whose entry holds `text`, which a swipe acts on.
  @MainActor
  private func cell(holding text: String, in app: XCUIApplication) -> XCUIElement {
    app.cells.containing(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
  }

  /// Waits for the open Session's conversation to land, so the screen has settled from being pushed.
  @MainActor
  private func landed(_ app: XCUIApplication) {
    XCTAssertTrue(elements("session.turn", in: app).firstMatch.waitForExistence(timeout: 10))
  }

  /// Opens the tree's sheet from the bar, and waits for it to land.
  @MainActor
  private func openTree(in app: XCUIApplication) {
    landed(app)
    let button = app.buttons["session.tree"]
    XCTAssertTrue(button.waitForExistence(timeout: 10))
    button.tap()
    XCTAssertTrue(
      element("tree.row", holding: "Find what holds the session lock", in: app).waitForExistence(timeout: 10))
  }

  @MainActor
  func testASubagentsRowPushesItsSessionToAnyDepthAndBackReturnsToTheListItWasTappedIn() {
    let app = launched(opening: delegating)
    XCTAssertTrue(
      element("session.barWords", holding: "Waiting for 4 subagents", in: app).waitForExistence(timeout: 10),
      "the parent's bar counts the subagents its Agent waits for, one of them only monitoring")
    let card = elements("session.turn", in: app).firstMatch
    XCTAssertTrue(card.waitForExistence(timeout: 10))
    card.tap()

    // The row: its name over what it was asked, its outcome and duration at the right.
    let writer = element("work.row", holding: "Writer", in: app)
    XCTAssertTrue(elements("work.row", in: app).firstMatch.waitForExistence(timeout: 10))
    app.scrolled(to: writer)
    XCTAssertTrue(writer.label.contains("Draft the fix"), writer.label)
    XCTAssertTrue(writer.label.contains("Failed · 12s"), writer.label)
    attach("A turn's work with its subagents' rows")
    element("work.row", holding: "Explorer", in: app).tap()

    // The Subagent's Session: its Title over its name and Model, its Delegation at the left, and no composer.
    titled("Find what held the lock", in: app)
    XCTAssertEqual(app.staticTexts["session.place"].label, "Explorer · haiku")
    let delegation = element("session.delegation", holding: "Find what held the session lock", in: app)
    XCTAssertTrue(delegation.waitForExistence(timeout: 10))
    XCTAssertTrue(delegation.label.contains("The delegating agent"), delegation.label)
    XCTAssertFalse(app.textViews["session.composer"].exists)
    XCTAssertFalse(app.textFields["session.composer"].exists, "a subagent's session takes no prompt")
    XCTAssertTrue(app.buttons["session.stop"].exists, "its bar stands alone, with Stop")
    attach("A subagent's session")

    // Its own Subagent pushes over it the same way.
    elements("session.turn", in: app).firstMatch.tap()
    let grepper = element("work.row", holding: "Grepper", in: app)
    XCTAssertTrue(grepper.waitForExistence(timeout: 10))
    grepper.tap()
    titled("Grep the logs for the lock", in: app)
    XCTAssertTrue(app.otherElements["session.bar"].waitForExistence(timeout: 10))
    XCTAssertFalse(app.buttons["session.stop"].exists, "one that cannot be stopped alone offers no Stop")
    attach("A subagent that cannot be stopped alone")

    // Back returns to the list it was tapped in.
    app.back.tap()
    XCTAssertTrue(element("work.row", holding: "Grepper", in: app).waitForExistence(timeout: 10))
  }

  @MainActor
  func testTheTreesButtonStandsUnderBackWhereTheBarIsVerticalAndAcrossFromItWhereItIsNot() {
    let app = launched(opening: delegating)
    landed(app)
    let button = app.buttons["session.tree"]
    XCTAssertTrue(button.waitForExistence(timeout: 10))
    let stands = button.frame
    let back = app.back.frame
    if app.barStandsVertically {
      XCTAssertEqual(stands.midX, back.midX, accuracy: 2, "in the bar, with Back")
      XCTAssertGreaterThan(stands.minY, back.maxY, "under Back")
      XCTAssertLessThan(stands.minY - back.maxY, back.height, "with nothing between")
    } else {
      XCTAssertTrue(app.navigationBars.buttons["session.tree"].exists)
      XCTAssertEqual(stands.midY, back.midY, accuracy: 2, "level with Back")
      XCTAssertGreaterThan(stands.midX, app.staticTexts["session.title"].frame.maxX, "beyond the title")
    }
    attach("The tree's button in the bar")
  }

  @MainActor
  func testTheTreesSheetSwitchesBetweenItsSessionsPushingPoppingOrStayingPut() {
    let app = launched(opening: delegating)
    titled("Find what holds the session lock", in: app)
    let button = app.buttons["session.tree"]
    XCTAssertTrue(button.waitForExistence(timeout: 10))
    button.tap()
    let top = element("tree.row", holding: "Find what holds the session lock", in: app)
    XCTAssertTrue(top.waitForExistence(timeout: 10))
    XCTAssertEqual(button.label, "6 subagents, 3 working", "counted once read")
    XCTAssertTrue(app.treeButtonWears("3"), "wearing how many work")
    XCTAssertTrue(top.isSelected, "the open session is highlighted")
    XCTAssertEqual(app.staticTexts["tree.count"].label, "6 · 3 working, 1 monitoring")
    attach("The tree as a sheet")
    // Every entry is drawn once the last is reached, the sheet rising as it is dragged where it does not show it.
    app.scrolled(
      to: element("tree.row", holding: "Review the lock's tests", in: app), over: app.otherElements["tree.sheet"])
    let rows = elements("tree.row", in: app)
    XCTAssertEqual(rows.count, 7)
    let order = (0..<rows.count).map { rows.element(boundBy: $0).label }
    XCTAssertTrue(order[1].contains("Run the lock's tests"), order[1])
    XCTAssertTrue(order[2].contains("Find what held the lock"), order[2])
    XCTAssertTrue(order[3].contains("Grep the logs for the lock"), order[3])
    XCTAssertTrue(order[4].contains("Monitoring 1m"), "a settled subagent watching reads monitoring: \(order[4])")

    // Chosen, an entry not on the stack is pushed.
    element("tree.row", holding: "Grep the logs for the lock", in: app).tap()
    titled("Grep the logs for the lock", in: app)

    // The one open does nothing more than close the sheet.
    openTree(in: app)
    XCTAssertTrue(element("tree.row", holding: "Grep the logs for the lock", in: app).isSelected)
    element("tree.row", holding: "Grep the logs for the lock", in: app).tap()
    XCTAssertFalse(app.otherElements["tree.sheet"].waitForExistence(timeout: 2))
    titled("Grep the logs for the lock", in: app)

    // One on the stack is popped back to.
    openTree(in: app)
    element("tree.row", holding: "Find what holds the session lock", in: app).tap()
    titled("Find what holds the session lock", in: app)
    app.back.tap()
    XCTAssertTrue(app.navigationBars["All workspaces"].waitForExistence(timeout: 10), "nothing was left above it")
  }

  @MainActor
  func testAWorkingSubagentIsStoppedByASwipeInTheTreeOrFromItsBarAskingNothing() {
    let app = launched(opening: delegating)
    openTree(in: app)

    cell(holding: "Run the lock's tests", in: app).swipeLeft()
    XCTAssertTrue(app.buttons["tree.stop"].waitForExistence(timeout: 5))
    app.buttons["tree.stop"].tap()
    let stopped = element("tree.row", holding: "haiku · Stopped", in: app)
    XCTAssertTrue(stopped.waitForExistence(timeout: 10), "stopped, without asking first")
    XCTAssertEqual(app.staticTexts["tree.count"].label, "6 · 2 working, 1 monitoring")
    XCTAssertTrue(app.treeButtonWears("2"), "the badge follows")
    attach("A subagent stopped by a swipe")

    // From its own bar: Explorer, and what it delegated with it.
    element("tree.row", holding: "Find what held the lock", in: app).tap()
    titled("Find what held the lock", in: app)
    let stop = app.buttons["session.stop"]
    XCTAssertTrue(stop.waitForExistence(timeout: 10))
    stop.tap()
    XCTAssertTrue(app.otherElements["session.bar"].waitForNonExistence(timeout: 10), "its work stopped")
    XCTAssertTrue(app.treeButtonWears(nil), "none works, so it wears no badge")
    XCTAssertEqual(app.buttons["session.tree"].label, "6 subagents")
    attach("The tree's button where no subagent works")
    openTree(in: app)
    XCTAssertTrue(element("tree.row", holding: "Grep the logs for the lock", in: app).label.contains("Stopped"))
    XCTAssertFalse(app.staticTexts["tree.count"].label.contains("working"))
  }

  @MainActor
  func testATreeAcrossServersNamesWhereEachWorksAndOpensOneOnAnotherServerInsideIt() {
    let app = launched("remoteSubagents", opening: delegating)
    openTree(in: app)

    // On the home lab, which the phone opens it on: where it works, its Server named, and a swipe stops it.
    let parser = element("tree.row", holding: "Write the parser", in: app)
    app.scrolled(to: parser, over: app.otherElements["tree.sheet"])
    XCTAssertTrue(parser.label.contains("homelab"), parser.label)
    // In an attic the phone is not paired with: named as the workstation names it, saying why it opens nothing.
    let lights = element("tree.row", holding: "Dim the lights", in: app)
    app.scrolled(to: lights, over: app.otherElements["tree.sheet"])
    XCTAssertTrue(lights.label.contains("attic"), lights.label)
    XCTAssertTrue(lights.label.contains("This phone is not paired with attic"), lights.label)
    let indexer = element("tree.row", holding: "Index the logs", in: app)
    app.scrolled(to: indexer, over: app.otherElements["tree.sheet"])
    XCTAssertTrue(indexer.label.contains("not answering"), indexer.label)
    attach("A tree across servers")

    // Chosen, it opens on the home lab inside the workstation's tree: named by the Subagent and where it works, its
    // bar saying what waits queued behind its work.
    app.scrolled(to: parser, over: app.otherElements["tree.sheet"])
    parser.tap()
    titled("Write the parser", in: app)
    XCTAssertEqual(app.staticTexts["session.place"].label, "Parser · haiku · homelab · parser")
    XCTAssertTrue(
      element("session.barWords", holding: "Working · 1 queued", in: app).waitForExistence(timeout: 10),
      "what waits queued behind its work")
    XCTAssertTrue(app.buttons["session.stop"].exists, "it is stopped on the home lab")
    attach("A subagent on another server")
  }

  @MainActor
  func testAStopRefusedInTheTreeIsSaidOnceInTheSheetAndNotBeneathIt() {
    let app = launched("subagentStopRefused", opening: delegating)
    openTree(in: app)
    cell(holding: "Run the lock's tests", in: app).swipeLeft()
    XCTAssertTrue(app.buttons["tree.stop"].waitForExistence(timeout: 5))
    app.buttons["tree.stop"].tap()
    let banners = elements("banner", in: app)
    XCTAssertTrue(banners.firstMatch.waitForExistence(timeout: 10), "the refusal is said")
    XCTAssertTrue(banners.firstMatch.label.contains("Could not stop the subagent"), banners.firstMatch.label)
    XCTAssertEqual(banners.count, 1, "in the sheet alone")
    attach("A stop refused in the tree")
  }

  @MainActor
  func testATreeNotInHandIsOfferedSayingLoadingAndOneThatCannotBeReadSaysWhy() {
    for (scenario, said, shown) in [
      ("unreadTree", "tree.loading", "A tree not yet in hand"),
      ("unreadableTree", "tree.failed", "A tree that cannot be read"),
    ] {
      let app = launched(scenario, opening: delegating)
      landed(app)
      // Offered as the session shows it has subagents, though they cannot be counted.
      let button = app.buttons["session.tree"]
      XCTAssertTrue(button.waitForExistence(timeout: 10))
      XCTAssertEqual(button.label, "Subagents")
      XCTAssertTrue(app.treeButtonWears(nil), scenario)
      button.tap()
      XCTAssertTrue(elements(said, in: app).firstMatch.waitForExistence(timeout: 10), scenario)
      XCTAssertFalse(elements("tree.row", in: app).firstMatch.exists)
      attach(shown)
      app.terminate()
    }
  }
}
