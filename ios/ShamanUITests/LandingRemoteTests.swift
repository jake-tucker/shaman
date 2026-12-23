import XCTest
import notify

/// Which Remote a new Session begins on, over the fake: the new-session screen says it where there is another to begin
/// on, a menu there moves it to another and finds a Workspace on it, and nothing else done in the app moves it.
final class LandingRemoteTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(_ scenario: String, _ arguments: String...) -> XCUIApplication {
    let app = XCUIApplication()
    // As a new scene opens, so that the landing is the scenario's, and not one an earlier test's scene kept.
    app.launchArguments = ["--fake", scenario, "--forget-scene"] + arguments
    app.launch()
    return app
  }

  @MainActor
  private func element(_ identifier: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any)[identifier]
  }

  @MainActor
  private func compose(_ app: XCUIApplication) {
    let compose = app.buttons["home.compose"]
    XCTAssertTrue(compose.waitForExistence(timeout: 10))
    compose.tap()
    XCTAssertTrue(element("landing.workspace", in: app).waitForExistence(timeout: 10))
  }

  /// Waits until the new-session screen stands in `workspace` on `remote`, which its menu says.
  @MainActor
  private func stands(on remote: String, in workspace: String, _ app: XCUIApplication, line: UInt = #line) {
    let menu = app.buttons.matching(identifier: "landing.remote")
    XCTAssertTrue(menu.waitForOne(NSPredicate(format: "value == %@", remote)), "on \(remote)", line: line)
    XCTAssertEqual(menu.firstMatch.label, "Begin on", line: line)
    let named = app.staticTexts.matching(identifier: "landing.workspace")
    XCTAssertTrue(named.waitForOne(NSPredicate(format: "label == %@", workspace)), "in \(workspace)", line: line)
  }

  /// Opens the menu of Remotes, attaches it as `picture` and chooses the one that reads `words`.
  @MainActor
  private func choose(_ words: String, picturing picture: String, in app: XCUIApplication) {
    app.scrolled(to: app.buttons["landing.remote"]).tap()
    let choice = app.buttons.matching(NSPredicate(format: "label == %@", words)).firstMatch
    XCTAssertTrue(choice.waitForExistence(timeout: 10), "the menu offers \(words)")
    attach(picture)
    choice.tap()
  }

  @MainActor
  func testChoosingARemoteFindsAWorkspaceThereKeepsWhatWasWrittenAndMovesWhereNewSessionsBegin() {
    let app = launched("several")
    compose(app)
    stands(on: "workstation", in: "shaman", app)
    let composer = element("landing.composer", in: app)
    composer.tap()
    composer.typeText("Tidy the build")

    app.scrolled(to: app.buttons["landing.remote"]).tap()
    let offered = ["workstation", "laptop", "homelab"].map { name in
      app.buttons.matching(NSPredicate(format: "label == %@", name)).firstMatch
    }
    XCTAssertTrue(offered[0].waitForExistence(timeout: 10))
    XCTAssertTrue(offered.allSatisfy(\.exists), "every Remote, and nothing of this phone")
    XCTAssertTrue(offered[0].isSelected, "the one stood on is ticked")
    XCTAssertFalse(offered[1].isSelected)
    XCTAssertLessThan(offered[0].frame.minY, offered[1].frame.minY, "as the sheet of servers lists them")
    XCTAssertLessThan(offered[1].frame.minY, offered[2].frame.minY)
    attach("The servers a session may begin on")
    offered[1].tap()

    stands(on: "laptop", in: "shaman", app)
    XCTAssertEqual(composer.value as? String, "Tidy the build", "what was written stays")
    attach("The same repository on another server")

    app.begin(on: "homelab")
    stands(on: "homelab", in: "home-assistant", app)
    app.back.tap()
    let beginsIn = app.descendants(matching: .any).matching(identifier: "home.beginsIn")
    XCTAssertTrue(
      beginsIn.waitForOne(NSPredicate(format: "label == %@", "New sessions begin in homelab · home-assistant")))
  }

  @MainActor
  func testAServerOutOfReachMayBeChosenAndTheScreenSaysNothingBeginsThere() {
    let app = launched("unreachable")
    compose(app)
    choose("homelab, Unreachable", picturing: "The servers, one out of reach", in: app)
    let line = element("landing.unreachable", in: app)
    XCTAssertTrue(line.waitForExistence(timeout: 10))
    XCTAssertEqual(line.label, "homelab is unreachable. Nothing begins there until it answers.")
    attach("A server out of reach chosen")
  }

  @MainActor
  func testAServerTooOldIsAskedAgainAndRefusedNamingItWhileTheLandingStays() {
    let app = launched("oneTooOld", "--trying-takes", "4")
    compose(app)
    choose("homelab, Update Shaman there", picturing: "The servers, one too old", in: app)
    let asking = element("landing.asking", in: app)
    XCTAssertTrue(asking.waitForExistence(timeout: 4))
    XCTAssertEqual(asking.label, "Asking homelab…")
    XCTAssertEqual(app.buttons["landing.remote"].value as? String, "workstation", "where a session would begin")
    attach("A server too old asked again")
    let refused = app.descendants(matching: .any).matching(
      NSPredicate(format: "label CONTAINS %@", "homelab runs a Shaman too old to work with this app")
    ).firstMatch
    XCTAssertTrue(refused.waitForExistence(timeout: 10))
    stands(on: "workstation", in: "shaman", app)
    attach("A server too old refused")
  }

  @MainActor
  func testAServerTooOldButUpdatedSinceIsMovedToAsItAnswers() {
    let app = launched("updatedSince")
    compose(app)
    choose("homelab, Update Shaman there", picturing: "The servers, one updated since", in: app)
    stands(on: "homelab", in: "home-assistant", app)
    attach("A server updated since moved to")
  }

  @MainActor
  func testAServerFoundTooOldIsLeftForTheOneChosenBeforeItSayingWhyAndStoodOnWhereThereIsNoOther() {
    let app = launched("turnsTooOld")
    compose(app)
    stands(on: "workstation", in: "shaman", app)
    let composer = element("landing.composer", in: app)
    composer.tap()
    composer.typeText("Tidy the build")
    notify_post("com.jaketucker.shaman.fake.tooOld")
    stands(on: "laptop", in: "design-system", app)
    let said = app.descendants(matching: .any).matching(
      NSPredicate(
        format: "label CONTAINS %@",
        "workstation runs a Shaman too old to work with this app: update Shaman there. New sessions begin in laptop")
    ).firstMatch
    XCTAssertTrue(said.waitForExistence(timeout: 10))
    XCTAssertEqual(composer.value as? String, "Tidy the build", "what was written stays")
    attach("A server found too old left for another")

    notify_post("com.jaketucker.shaman.fake.tooOld")
    // The one server left to begin on, no menu offers another.
    let place = app.staticTexts.matching(identifier: "landing.place")
    XCTAssertTrue(place.waitForOne(NSPredicate(format: "label == %@", "homelab · home-assistant")))
    notify_post("com.jaketucker.shaman.fake.tooOld")
    let line = element("landing.unreachable", in: app)
    XCTAssertTrue(line.waitForExistence(timeout: 10))
    XCTAssertEqual(
      line.label,
      "homelab runs a Shaman too old to work with this app: update Shaman there. Nothing begins there until then.")
    XCTAssertEqual(app.buttons["landing.remote"].value as? String, "homelab", "there is nowhere better")
    attach("Every server too old")
  }

  @MainActor
  func testWithOneServerTheScreenNamesNoneAndOffersNone() {
    let app = launched("paired")
    compose(app)
    XCTAssertTrue(app.buttons["landing.elsewhere"].exists)
    XCTAssertFalse(app.buttons["landing.remote"].exists)
    XCTAssertEqual(element("landing.place", in: app).label, "shaman")
    attach("One server alone")
  }

  @MainActor
  func testASessionOpenedElsewhereIsReadThereAndTheLandingStaysWhereItStood() {
    let app = launched("several")
    let row = app.descendants(matching: .any).matching(identifier: "listing.active")
      .matching(NSPredicate(format: "label CONTAINS %@", "Port the invoice rounding fix to v2")).firstMatch
    XCTAssertTrue(app.descendants(matching: .any)["listing.active"].firstMatch.waitForExistence(timeout: 10))
    app.scrolled(to: row).tap()
    let place = element("session.place", in: app)
    XCTAssertTrue(place.waitForExistence(timeout: 10))
    XCTAssertTrue(place.label.hasPrefix("laptop · billing-api"), place.label)
    XCTAssertTrue(element("session.turn", in: app).firstMatch.waitForExistence(timeout: 10), "read from the laptop")
    attach("A session open on a server the landing does not stand on")

    app.back.tap()
    let beginsIn = element("home.beginsIn", in: app)
    XCTAssertTrue(beginsIn.waitForExistence(timeout: 10))
    XCTAssertEqual(beginsIn.label, "New sessions begin in workstation · shaman")
    compose(app)
    stands(on: "workstation", in: "shaman", app)
  }
}
