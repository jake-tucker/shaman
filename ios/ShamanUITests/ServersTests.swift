import XCTest

/// The Servers section of the sheet of Servers, Relays and This device, over the fake: a Remote is renamed from its row
/// and removed by a swipe with a confirmation; "Pair another server" opens the pairing screen; where the Pairing under
/// the Outlook ends, by removal on either side, the Outlook turns to another Remote saying why, or the phone, left with
/// none, offers pairing alone; and "This device" says what a change of name reaches.
final class ServersTests: XCTestCase {
  override func setUp() {
    continueAfterFailure = false
  }

  @MainActor
  private func launched(_ scenario: String, _ arguments: [String] = []) -> XCUIApplication {
    let app = XCUIApplication()
    // A notice stands until the test is over, however long a loaded Mac takes to look for it.
    app.launchArguments = ["--fake", scenario, "--forget-scene", "--notice-stands", "3600"] + arguments
    app.launch()
    return app
  }

  @MainActor
  private func element(_ identifier: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any)[identifier]
  }

  /// Waits for `element` to go, answering whether it went within `timeout`.
  private func gone(_ element: XCUIElement, within timeout: TimeInterval = 10) -> Bool {
    let expectation = XCTNSPredicateExpectation(predicate: NSPredicate(format: "exists == false"), object: element)
    return XCTWaiter.wait(for: [expectation], timeout: timeout) == .completed
  }

  /// Opens the sheet of Servers, Relays and This device from the listing's bottom bar.
  @MainActor
  private func openSheet(_ app: XCUIApplication) {
    let servers = app.buttons["home.servers"]
    XCTAssertTrue(servers.waitForExistence(timeout: 10))
    servers.tap()
    XCTAssertTrue(app.navigationBars["Servers & device"].waitForExistence(timeout: 10))
  }

  /// Closes the sheet, as a swipe down does.
  @MainActor
  private func closeSheet(_ app: XCUIApplication) {
    let bar = app.navigationBars["Servers & device"]
    bar.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5))
      .press(
        forDuration: 0.1, thenDragTo: app.point(across: 0.5, down: 0.98), withVelocity: .fast, thenHoldForDuration: 0)
    XCTAssertTrue(gone(bar), "the sheet closed")
  }

  /// Writes `name` over the name of the Remote `remote` in its row, and keeps it.
  @MainActor
  private func rename(_ remote: String, to name: String, in app: XCUIApplication) {
    app.write(name, over: "server.\(remote)")
  }

  /// What the core says of its own accord, beginning `words`, wherever it stands.
  @MainActor
  private func notice(beginning words: String, in app: XCUIApplication) -> XCUIElement {
    app.descendants(matching: .any).matching(NSPredicate(format: "label BEGINSWITH %@", words)).firstMatch
  }

  /// Swipes the row of the Remote `remote` and confirms its removal, checking what is asked first.
  @MainActor
  private func remove(_ remote: String, in app: XCUIApplication) {
    let row = app.textFields["server.\(remote)"]
    XCTAssertTrue(row.waitForExistence(timeout: 10))
    row.swipeLeft()
    let swiped = app.buttons["server.\(remote).remove"]
    XCTAssertTrue(swiped.waitForExistence(timeout: 5))
    swiped.tap()
    let confirm = app.buttons["server.remove.confirm"].firstMatch
    XCTAssertTrue(confirm.waitForExistence(timeout: 5))
    let asked = app.staticTexts.matching(NSPredicate(format: "label BEGINSWITH %@", "This phone removes \(remote)"))
    XCTAssertTrue(asked.firstMatch.exists, "what removing ends is said first")
    attach("Removing a server asks first")
    confirm.tap()
  }

  @MainActor
  func testARemoteIsRenamedFromItsRowARefusedNameStayingBesideWhy() {
    let app = launched("several")
    openSheet(app)
    attach("The servers section")

    rename("workstation", to: "laptop", in: app)
    let refusal = app.staticTexts["server.workstation.refusal"]
    XCTAssertTrue(refusal.waitForExistence(timeout: 10))
    XCTAssertEqual(refusal.label, "This phone holds another server as laptop; choose another name")
    XCTAssertEqual(app.textFields["server.workstation"].value as? String, "laptop", "what was written stays")
    attach("A refused server name")

    rename("workstation", to: "studio", in: app)
    let renamed = app.textFields["server.studio"]
    XCTAssertTrue(renamed.waitForExistence(timeout: 10))
    XCTAssertTrue(gone(refusal), "nothing refused stands")
    XCTAssertEqual(renamed.value as? String, "studio")
    attach("A renamed server")

    closeSheet(app)
    XCTAssertEqual(
      element("home.beginsIn", in: app).label, "New sessions begin in studio · shaman", "the landing keeps it")
    attach("The listing after a rename")
  }

  @MainActor
  func testARemoteRemovedByASwipeMovesTheLandingToAnotherSayingSo() {
    // The laptop is chosen, and then the workstation again.
    let app = launched("several")
    XCTAssertTrue(app.buttons["home.compose"].waitForExistence(timeout: 10))
    app.buttons["home.compose"].tap()
    let menu = app.buttons.matching(identifier: "landing.remote")
    for remote in ["laptop", "workstation"] {
      app.begin(on: remote)
      XCTAssertTrue(menu.waitForOne(NSPredicate(format: "value == %@", remote)))
    }
    app.back.tap()
    openSheet(app)
    remove("workstation", in: app)

    XCTAssertTrue(gone(app.textFields["server.workstation"]))
    XCTAssertTrue(app.textFields["server.laptop"].exists)
    let said = notice(beginning: "workstation was removed", in: app)
    XCTAssertTrue(said.waitForExistence(timeout: 10))
    XCTAssertEqual(said.label, "workstation was removed. New sessions begin in laptop · design-system")
    attach("A server removed")

    closeSheet(app)
    XCTAssertEqual(element("home.beginsIn", in: app).label, "New sessions begin in laptop · design-system")
    attach("The listing after a removal")
  }

  @MainActor
  func testAPhoneLeftWithNoRemoteOffersPairingAlone() {
    let app = launched("paired")
    openSheet(app)
    remove("workstation", in: app)

    XCTAssertTrue(app.buttons["pairing.paste"].waitForExistence(timeout: 10))
    XCTAssertFalse(app.buttons["home.servers"].exists, "no listing stands")
    attach("A phone left with no server")
  }

  @MainActor
  func testPairAnotherServerOpensThePairingScreen() {
    let app = launched("paired")
    openSheet(app)
    let pairAnother = app.buttons["servers.pairAnother"]
    XCTAssertTrue(pairAnother.waitForExistence(timeout: 10))
    pairAnother.tap()
    XCTAssertTrue(app.buttons["pairing.paste"].waitForExistence(timeout: 10))
    XCTAssertTrue(app.staticTexts["Pair with a server"].exists)
    attach("Pairing another server")
  }

  @MainActor
  func testAServerThatRemovesThisPhoneMovesTheLandingToTheRemoteChosenBefore() {
    let app = launched("removedThere", ["--removed-after", "8"])
    let beginsIn = element("home.beginsIn", in: app)
    XCTAssertTrue(beginsIn.waitForExistence(timeout: 10))
    XCTAssertEqual(beginsIn.label, "New sessions begin in workstation · shaman")

    let said = notice(beginning: "workstation removed this phone", in: app)
    XCTAssertTrue(said.waitForExistence(timeout: 15))
    XCTAssertEqual(
      said.label,
      "workstation removed this phone; pair with it again to reach it. New sessions begin in laptop · design-system")
    XCTAssertEqual(beginsIn.label, "New sessions begin in laptop · design-system", "the laptop was chosen before it")
    attach("A server removed this phone")
  }

  @MainActor
  func testASessionOpenOnAServerThatRemovesThisPhoneIsReadNoMore() {
    let app = launched("removedThere", ["--removed-after", "8", "--open", "workstation-key/1"])
    XCTAssertTrue(element("session.title", in: app).waitForExistence(timeout: 10))
    XCTAssertTrue(element("session.composer", in: app).waitForExistence(timeout: 10), "read and written to")

    let gone = app.staticTexts["session.gone"]
    XCTAssertTrue(gone.waitForExistence(timeout: 20))
    XCTAssertEqual(gone.label, "This phone is no longer paired with the server this session is on")
    XCTAssertFalse(element("session.composer", in: app).exists, "nothing is offered on it")
    attach("A session on a server that removed this phone")
  }

  @MainActor
  func testAPhoneWhoseOneServerRemovesItOffersPairingAloneSayingWhy() {
    let app = launched("lastRemovedThere", ["--removed-after", "8"])
    XCTAssertTrue(app.buttons["home.servers"].waitForExistence(timeout: 10))

    XCTAssertTrue(app.buttons["pairing.paste"].waitForExistence(timeout: 15))
    let said = notice(beginning: "workstation removed this phone", in: app)
    XCTAssertTrue(said.waitForExistence(timeout: 10))
    XCTAssertEqual(said.label, "workstation removed this phone; pair with it again to reach it")
    attach("The one server removed this phone")
  }

  @MainActor
  func testThisDeviceSaysANewNameReachesServersPairedFromThenOn() {
    let app = launched("paired")
    openSheet(app)
    let note = app.staticTexts["device.name.note"]
    app.scrolled(to: note)
    XCTAssertEqual(
      note.label,
      "Servers paired from now on know this phone by this name. Those already paired keep the name they were given.")
    attach("This device")
  }
}
