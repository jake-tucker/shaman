import XCTest

/// Choosing the Agent a Session is begun with, over the fake: the tiles of the new-session screen, each a whole
/// combination taken in one tap, the sheet behind "Other model", which opens only when asked for, and the combination
/// begun with kept among the tiles.
final class ModelSelectorTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  /// The app over the fake's `scenario`, its new-session screen open as a new scene's.
  @MainActor
  private func composing(_ scenario: String = "composing") -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", scenario, "--forget-scene", "--compose"]
    app.launch()
    XCTAssertTrue(app.descendants(matching: .any)["landing.title"].waitForExistence(timeout: 10))
    return app
  }

  /// The tiles as they read, in order, once there are `count` of them.
  @MainActor
  private func tiles(_ count: Int, in app: XCUIApplication, file: StaticString = #filePath, line: UInt = #line)
    -> [XCUIElement]
  {
    let tiles = app.buttons.matching(identifier: "landing.models.tile")
    // The last of them stands, looked for and not timed; one more would be one too many.
    XCTAssertTrue(tiles.element(boundBy: count - 1).waitForExistence(timeout: 20), file: file, line: line)
    XCTAssertEqual(tiles.count, count, file: file, line: line)
    return tiles.allElementsBoundByIndex
  }

  /// Waits until the tile reading `label` is the one chosen.
  @MainActor
  private func chosen(_ label: String, in app: XCUIApplication, file: StaticString = #filePath, line: UInt = #line) {
    let tiles = app.buttons.matching(identifier: "landing.models.tile")
    XCTAssertTrue(
      tiles.waitForOne(NSPredicate(format: "label == %@ AND selected == YES", label)),
      "\(label) is chosen: \(tiles.allElementsBoundByIndex.map { "\($0.label) \($0.isSelected)" })", file: file,
      line: line)
    XCTAssertEqual(
      tiles.matching(NSPredicate(format: "selected == YES")).count, 1, "and it alone", file: file, line: line)
  }

  /// Opens the sheet by "Other model".
  @MainActor
  private func otherModel(_ app: XCUIApplication) -> XCUIElement {
    app.scrolled(to: app.buttons["landing.models.other"]).tap()
    let done = app.buttons["models.done"]
    XCTAssertTrue(done.waitForExistence(timeout: 10), "the sheet opens once asked for")
    return done
  }

  /// The sheet's row of the Model `name`.
  @MainActor
  private func row(_ name: String, in app: XCUIApplication) -> XCUIElement {
    app.buttons.matching(identifier: "models.row").matching(NSPredicate(format: "label BEGINSWITH %@", name))
      .firstMatch
  }

  /// The sheet's row of the Model `name`, found by searching the sheet for it over what it was searched for `before`,
  /// as a reader finds one further down than the sheet shows: a sheet at half height grows before its list scrolls.
  @MainActor
  private func found(
    _ name: String, after before: String = "", in app: XCUIApplication, file: StaticString = #filePath,
    line: UInt = #line
  ) -> XCUIElement {
    let search = app.searchFields.firstMatch
    XCTAssertTrue(search.waitForExistence(timeout: 10), file: file, line: line)
    search.tap()
    search.typeText(String(repeating: XCUIKeyboardKey.delete.rawValue, count: before.count) + name)
    // Looked for, and not on a clock. The sheet's bar holds the search alone once it has made room for it, and the
    // list holds what was searched for alone once the row that stood first, or was found last, has gone.
    XCTAssertTrue(app.buttons["models.done"].waitForNonExistence(timeout: 20), "searching", file: file, line: line)
    XCTAssertTrue(
      self.row(before.isEmpty ? "Fable 5.2" : before, in: app).waitForNonExistence(timeout: 20),
      "the list is searched", file: file, line: line)
    XCTAssertTrue(
      app.buttons.matching(identifier: "models.row").waitForOne(NSPredicate(format: "label BEGINSWITH %@", name)),
      "\(name) is found", file: file, line: line)
    let row = row(name, in: app)
    return row
  }

  @MainActor
  func testATileTakesItsModelAndItsOptionsInOneTapAndTheSheetOpensOnlyWhenAskedFor() {
    let app = composing()
    let stood = tiles(3, in: app)
    XCTAssertEqual(
      stood.map(\.label),
      [
        "Fable 5.2, Claude · high · default", "Opus 5.5, Claude · xhigh · Fast",
        "GPT-5.2 Codex, Codex · medium · normal",
      ], "the Server's own, then the ones last begun with")
    chosen("Fable 5.2, Claude · high · default", in: app)
    XCTAssertEqual(app.buttons["landing.models.other"].label, "Other model")
    XCTAssertFalse(app.descendants(matching: .any)["landing.agent"].exists, "in the Agent line's place")
    attach("The model selector as the screen opens")

    app.scrolled(to: stood[1]).tap()
    chosen("Opus 5.5, Claude · xhigh · Fast", in: app)
    XCTAssertFalse(app.buttons["models.done"].exists, "no sheet opens by itself")
    app.scrolled(to: stood[0]).tap()
    chosen("Fable 5.2, Claude · high · default", in: app)
    XCTAssertFalse(app.buttons["models.done"].exists)
    // Nor does choosing raise the keyboard.
    XCTAssertFalse(app.keyboards.firstMatch.exists)
  }

  @MainActor
  func testAModelChosenInTheSheetStandsAmongTheTilesAtOnceHoweverTheSheetGoes() {
    let app = composing()
    _ = tiles(3, in: app)
    let done = otherModel(app)
    XCTAssertTrue(app.navigationBars["Model"].exists)
    XCTAssertTrue(row("Fable 5.2", in: app).isSelected, "the one chosen is ticked")
    XCTAssertTrue(row("Fable 5.2", in: app).label.contains("$$$ · 1M"), row("Fable 5.2", in: app).label)
    let providers = app.descendants(matching: .any).matching(identifier: "models.provider")
    XCTAssertTrue(providers.matching(NSPredicate(format: "label == %@", "Claude")).firstMatch.exists)
    // Its options stand at the sheet's foot: a menu and a switch.
    XCTAssertTrue(app.descendants(matching: .any)["models.option.effort"].exists)
    let fast = app.switches["models.option.fast"]
    XCTAssertEqual(fast.value as? String, "0")
    attach("The sheet behind Other model")

    // One that cannot be chosen is dimmed, saying why.
    let gemini = found("Gemini 3 Pro", in: app)
    XCTAssertFalse(gemini.isEnabled)
    XCTAssertTrue(gemini.label.contains("Unavailable"), gemini.label)

    found("Sonnet 5.5", after: "Gemini 3 Pro", in: app).tap()
    XCTAssertTrue(
      app.buttons.matching(identifier: "models.row").waitForOne(
        NSPredicate(format: "label BEGINSWITH %@ AND selected == YES", "Sonnet 5.5")), "chosen, it is ticked")
    XCTAssertFalse(fast.exists, "and the options at the foot are its own")
    app.swipeSheetAway()
    XCTAssertTrue(done.waitForNonExistence(timeout: 10))
    let stood = tiles(3, in: app)
    XCTAssertEqual(
      stood.map(\.label),
      ["Fable 5.2, Claude · high · default", "Sonnet 5.5, Claude · medium", "Opus 5.5, Claude · xhigh · Fast"],
      "what was chosen stands second, swiped away or done")
    chosen("Sonnet 5.5, Claude · medium", in: app)
    attach("A model chosen in the sheet, among the tiles")

    // An option set changes what is chosen, shown the same way.
    _ = otherModel(app)
    XCTAssertTrue(row("Opus 5.5", in: app).waitForExistence(timeout: 10), "opened again, it is searched for nothing")
    row("Opus 5.5", in: app).tap()
    XCTAssertTrue(fast.waitForExistence(timeout: 10))
    // The switch itself, where the row holds one, as a tap in the row's middle falls on its label.
    if fast.switches.firstMatch.exists {
      fast.switches.firstMatch.tap()
    } else {
      fast.tap()
    }
    XCTAssertTrue(
      app.switches.matching(identifier: "models.option.fast").waitForOne(NSPredicate(format: "value == '1'")),
      "turned on")
    app.buttons["models.done"].tap()
    XCTAssertTrue(done.waitForNonExistence(timeout: 10))
    chosen("Opus 5.5, Claude · high · Fast", in: app)
  }

  @MainActor
  func testTheSheetIsSearchedByTheNameOfAModelOrItsProvider() {
    let app = composing()
    _ = otherModel(app)
    let search = app.searchFields.firstMatch
    XCTAssertTrue(search.waitForExistence(timeout: 10))
    search.tap()
    search.typeText("codex")
    let rows = app.buttons.matching(identifier: "models.row")
    XCTAssertTrue(row("GPT-5.2 mini", in: app).waitForExistence(timeout: 10), "a Provider's name finds its Models")
    XCTAssertTrue(rows.waitForOne(NSPredicate(format: "label BEGINSWITH %@", "GPT-5.2 Codex")))
    XCTAssertFalse(row("Fable 5.2", in: app).exists)
    search.typeText(" nothing like it")
    let nothing = app.descendants(matching: .any)["models.nothing"]
    XCTAssertTrue(nothing.waitForExistence(timeout: 10))
    XCTAssertEqual(nothing.label, "No models match")
    attach("The sheet searched for what no model matches")
  }

  @MainActor
  func testASessionBegunWithACombinationKeepsItAmongTheTilesAndTheNextScreenStartsOnTheServersOwn() {
    let app = composing()
    _ = tiles(3, in: app)
    _ = otherModel(app)
    found("Haiku 5.5", in: app).tap()
    // While it is searched the sheet's bar holds the search alone, so it is swiped away.
    app.swipeSheetAway()
    chosen("Haiku 5.5, Claude", in: app)

    let composer = app.descendants(matching: .any)["landing.composer"]
    composer.tap()
    composer.typeText("Trim the shell startup")
    app.buttons["landing.send"].tap()
    XCTAssertTrue(app.descendants(matching: .any)["session.barWords"].waitForExistence(timeout: 10))
    app.back.tap()
    XCTAssertTrue(app.buttons["home.compose"].waitForExistence(timeout: 10))
    app.buttons["home.compose"].tap()
    let stood = tiles(3, in: app)
    XCTAssertEqual(
      stood.map(\.label),
      ["Fable 5.2, Claude · high · default", "Haiku 5.5, Claude", "Opus 5.5, Claude · xhigh · Fast"],
      "begun with, it is kept, the latest first")
    chosen("Fable 5.2, Claude · high · default", in: app)
    attach("The tiles after a session was begun with another model")
  }

  @MainActor
  func testAnAcpProvidersModelsAreChosenTheSameWay() {
    let app = composing("acpProvider")
    let stood = tiles(1, in: app)
    XCTAssertEqual(stood.map(\.label), ["Gemini 3 Pro, Gemini CLI · default · default"])
    _ = otherModel(app)
    XCTAssertTrue(row("Gemini 3 Flash", in: app).waitForExistence(timeout: 10))
    XCTAssertTrue(app.descendants(matching: .any)["models.option.mode"].exists, "its Mode at the sheet's foot")
    attach("An ACP Provider's models")
  }

  @MainActor
  func testAModeIsShownDisabledSayingWhyWhereTheServerLimitsThePhone() {
    let app = composing("acpLimited")
    let stood = tiles(1, in: app)
    XCTAssertEqual(stood.map(\.label), ["Gemini 3 Pro, Gemini CLI · default"], "claiming no mode, the one kept neither")
    _ = otherModel(app)
    let why = app.staticTexts["models.option.mode.why"]
    XCTAssertTrue(why.waitForExistence(timeout: 10))
    XCTAssertEqual(why.label, "Requires unrestricted access on the server")
    let mode = app.descendants(matching: .any)["models.option.mode"]
    XCTAssertTrue(mode.exists, "shown all the same")
    XCTAssertFalse(mode.isEnabled)
    attach("A mode its server does not let this phone choose")

    // Another Model is chosen as ever, and has no mode to say anything of.
    row("Gemini 3 Flash", in: app).tap()
    XCTAssertTrue(why.waitForNonExistence(timeout: 10))
    app.buttons["models.done"].tap()
    chosen("Gemini 3 Flash, Gemini CLI", in: app)
  }
}
