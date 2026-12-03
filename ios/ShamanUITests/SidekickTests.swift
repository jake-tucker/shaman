import XCTest

/// A Sidekick's tree over the fake: its sheet is headed "Subagents", as every tree is, and stands the Subagents it
/// spawned alone; one opens as any Subagent's Session does, from the sheet or from its row among the Sidekick's Turn's
/// work.
final class SidekickTests: XCTestCase {
  /// The Sidekick's Session in `sidekick`.
  private let sidekick = "workstation-key/20"

  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(opening session: String) -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", "sidekick", "--open", session]
    app.launch()
    return app
  }

  @MainActor
  private func element(_ identifier: String, holding text: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any).matching(identifier: identifier)
      .matching(NSPredicate(format: "label CONTAINS %@", text)).firstMatch
  }

  /// Waits until the open Session's Title reads `expected`.
  @MainActor
  private func titled(_ expected: String, in app: XCUIApplication) {
    let title = app.staticTexts.matching(identifier: "session.title")
      .matching(NSPredicate(format: "label == %@", expected)).firstMatch
    XCTAssertTrue(title.waitForExistence(timeout: 10), "the Session titled \(expected) shows")
  }

  /// Opens the tree's sheet from the navigation bar once the conversation has landed.
  @MainActor
  private func openTree(in app: XCUIApplication) {
    XCTAssertTrue(
      app.descendants(matching: .any).matching(identifier: "session.turn").firstMatch.waitForExistence(timeout: 10))
    let button = app.buttons["session.tree"]
    XCTAssertTrue(button.waitForExistence(timeout: 10))
    button.tap()
    XCTAssertTrue(element("tree.row", holding: "Plan the week", in: app).waitForExistence(timeout: 10))
  }

  @MainActor
  func testASidekicksTreeIsHeadedSubagentsAndStandsItsOwnSubagentsAlone() {
    let app = launched(opening: sidekick)
    titled("Plan the week", in: app)
    openTree(in: app)
    XCTAssertTrue(app.staticTexts["Subagents"].exists, "a Sidekick's tree is headed Subagents")
    XCTAssertTrue(app.treeButtonWears("1"))
    XCTAssertEqual(app.staticTexts["tree.count"].label, "2 · 1 working")
    XCTAssertTrue(element("tree.row", holding: "Lay out the week's work", in: app).exists)
    XCTAssertTrue(element("tree.row", holding: "Find what each machine is doing", in: app).exists)
    XCTAssertFalse(element("tree.row", holding: "Write the parser", in: app).exists, "it acted on that, not spawned it")
    attach("A sidekick's tree")

    element("tree.row", holding: "Find what each machine is doing", in: app).tap()
    titled("Find what each machine is doing", in: app)
    XCTAssertFalse(app.textFields["session.composer"].exists, "a Subagent's Session takes no Prompt")
    openTree(in: app)
    XCTAssertTrue(
      element("tree.row", holding: "Find what each machine is doing", in: app).isSelected, "its tree is its Sidekick's")
  }

  @MainActor
  func testASubagentsRowAmongTheSidekicksWorkOpensItsSession() {
    let app = launched(opening: sidekick)
    titled("Plan the week", in: app)
    let card = app.descendants(matching: .any).matching(identifier: "session.turn").firstMatch
    XCTAssertTrue(card.waitForExistence(timeout: 10))
    card.tap()
    let planner = element("work.row", holding: "Planner", in: app)
    XCTAssertTrue(planner.waitForExistence(timeout: 10))
    attach("A sidekick's work with its subagents' rows")
    planner.tap()
    titled("Lay out the week's work", in: app)
  }
}
