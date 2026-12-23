import XCTest
import notify

/// What each server lets this phone do, over the fake: a server that lets it only read, one that holds it to routine
/// work, one that pauses it, before the app opens and while a Session is open, and a Subagent held to less than its
/// spawner.
final class AccessTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(_ scenario: String, _ arguments: String...) -> XCUIApplication {
    let app = XCUIApplication()
    app.launchArguments = ["--fake", scenario, "--forget-scene"] + arguments
    app.launch()
    return app
  }

  @MainActor
  private func element(_ identifier: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any).matching(identifier: identifier).firstMatch
  }

  @MainActor
  func testASessionThatMayOnlyBeReadSaysSoInItsComposersPlaceAndPresentsNothing() {
    let app = launched("limited", "--open", "workstation-key/3")
    let line = element("session.withheld", in: app)
    XCTAssertTrue(line.waitForExistence(timeout: 20))
    XCTAssertTrue(line.label.contains("Read-only access on workstation"), line.label)
    XCTAssertEqual(element("session.tag", in: app).label, "read-only")
    let words = app.staticTexts.matching(identifier: "session.barWords")
    XCTAssertTrue(words.waitForOne(NSPredicate(format: "label == %@", "Approval waiting")))
    XCTAssertFalse(element("approval.sheet", in: app).exists, "its approval presents no sheet")
    XCTAssertFalse(app.buttons["session.review"].exists)
    XCTAssertFalse(app.buttons["session.stop"].exists)
    XCTAssertFalse(element("session.composer", in: app).exists)
    attach("A session that may only be read, its approval said to wait")
  }

  @MainActor
  func testASessionPastTheLimitIsLoweredByOneTapAndThenTakesAPrompt() {
    let app = launched("limited", "--open", "laptop-key/5")
    let words = app.staticTexts["session.aboveCeilingWords"]
    XCTAssertTrue(words.waitForExistence(timeout: 20))
    XCTAssertTrue(words.label.contains("exceeds your routine limit on laptop"), words.label)
    let composer = element("session.composer", in: app)
    composer.tap()
    composer.typeText("Try the other rounding")
    XCTAssertTrue(
      app.descendants(matching: .any).matching(identifier: "session.composer")
        .waitForOne(NSPredicate(format: "value == %@", "Try the other rounding")))
    XCTAssertFalse(app.buttons["session.send"].isEnabled)
    attach("A session above the limit, with the tap that lowers it")

    let lower = app.buttons["session.lowerPosture"]
    XCTAssertEqual(lower.label, "Lower this session to Accept edits")
    lower.tap()
    XCTAssertTrue(words.waitForNonExistence(timeout: 20), "asking nothing first")
    XCTAssertEqual(composer.value as? String, "Try the other rounding", "what was written stays")
    XCTAssertTrue(
      app.buttons.matching(identifier: "session.send").waitForOne(NSPredicate(format: "enabled == true")))
    app.buttons["session.send"].tap()
    let sent = app.descendants(matching: .any).matching(
      NSPredicate(format: "identifier == 'session.userMessage' AND label CONTAINS %@", "Try the other rounding"))
    XCTAssertTrue(sent.firstMatch.waitForExistence(timeout: 20))
  }

  @MainActor
  func testAPausedServersSessionsGiveWayToOneRowAndTheSheetOfServersSaysWhatEachAllows() {
    let app = launched("limited")
    XCTAssertTrue(app.navigationBars["All workspaces"].waitForExistence(timeout: 20))
    let begins = element("home.beginsIn", in: app)
    XCTAssertEqual(begins.label, "No new sessions on workstation · read-only")
    XCTAssertTrue(app.buttons["home.compose"].isEnabled, "the laptop takes one")
    let row = app.scrolled(to: element("listing.withheld", in: app))
    XCTAssertEqual(row.label, "homelab [access paused]")
    XCTAssertFalse(app.buttons["listing.unreachable"].exists)
    attach("The home lab's sessions given way to one row")

    app.buttons["home.servers"].tap()
    for (server, access) in [
      ("workstation", "Observe · ask"), ("laptop", "Operate · routine"), ("homelab", "Paused"),
    ] {
      let said = app.staticTexts["server.\(server).access"]
      XCTAssertTrue(said.waitForExistence(timeout: 10))
      XCTAssertEqual(said.label, access)
    }
    attach("What each server lets this phone do")
  }

  @MainActor
  func testTheNewSessionScreenSaysWhyNoneMayBeginThereAndLeadsToAServerThatTakesOne() {
    let app = launched("limited", "--compose")
    let line = element("landing.withheld", in: app)
    XCTAssertTrue(line.waitForExistence(timeout: 20))
    XCTAssertTrue(line.label.contains("Read-only access on workstation"), line.label)
    XCTAssertFalse(element("landing.composer", in: app).exists)
    attach("No session may begin on the workstation")

    app.buttons["landing.elsewhere"].tap()
    XCTAssertTrue(element("picker.note", in: app).waitForExistence(timeout: 10))
    app.scrolled(to: app.buttons["workspace/laptop/billing-api"]).tap()
    XCTAssertTrue(element("landing.composer", in: app).waitForExistence(timeout: 10))
    XCTAssertEqual(element("landing.tag", in: app).label, "routine limit")
  }

  /// Has the fake's workstation pause the phone, or let it go on again, as the test says it, whatever the test has taken
  /// to get there.
  private func post(_ name: String) {
    XCTAssertEqual(notify_post("com.jaketucker.shaman.fake.\(name)"), UInt32(NOTIFY_STATUS_OK))
  }

  @MainActor
  func testAServerPausingThePhoneKeepsTheOpenSessionReadableAndGivesItsComposerBackByItself() {
    let app = launched("pausedThere", "--open", "workstation-key/7")
    let composers = app.descendants(matching: .any).matching(identifier: "session.composer")
    let written = NSPredicate(format: "value == %@", "And the docs")
    let composer = composers.firstMatch
    XCTAssertTrue(composer.waitForExistence(timeout: 20))
    XCTAssertTrue(element("session.turn", in: app).waitForExistence(timeout: 20), "its conversation is read")
    composer.tap()
    composer.typeText("And the docs")
    XCTAssertTrue(composers.waitForOne(written))

    post("pause")
    let line = element("session.withheld", in: app)
    XCTAssertTrue(line.waitForExistence(timeout: 20))
    XCTAssertTrue(line.label.contains("Access to the server is paused"), line.label)
    XCTAssertFalse(composer.exists)
    XCTAssertTrue(element("session.turn", in: app).exists, "what was read stands")
    attach("A session kept readable while its server pauses the phone")

    post("resume")
    XCTAssertTrue(composers.waitForOne(written), "back by itself, holding what was written")
    XCTAssertTrue(line.waitForNonExistence(timeout: 20))
  }

  @MainActor
  func testASubagentHeldToLessThanItsSpawnerSaysSoInItsHeader() {
    let app = launched("cappedSubagent", "--open", "homelab-key/12.7")
    let tag = element("session.tag", in: app)
    XCTAssertTrue(tag.waitForExistence(timeout: 20))
    XCTAssertEqual(tag.label, "Accept edits (capped)")
    attach("A subagent its server holds to less")
  }
}
