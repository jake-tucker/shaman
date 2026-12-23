import Foundation
import ShamanCore
import Testing

@testable import ShamanUI

/// What each server lets this phone do, as its models hold it over the fake: the `limited` phone reads the workstation's
/// Sessions alone, works on the laptop up to routine work, and is paused by the home lab.
@Suite @MainActor struct AccessTests {
  private func until(_ done: () -> Bool) async throws {
    for _ in 0..<500 where !done() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(done())
  }

  /// The Session `session` open over `core` and followed until it has been read.
  private func opened(_ session: String, over core: FakeWindow) async throws -> (SessionModel, Task<Void, Never>) {
    let model = SessionModel(core: core, session: session, failureStands: .seconds(3600))
    let following = Task { await model.follow() }
    try await until { model.frame != nil && model.conversation.read }
    return (model, following)
  }

  @Test func eachServersRowSaysWhatItLetsThisPhoneDoAndOneTooOldToSayNothing() async throws {
    for (scenario, said) in [
      (FakeCore.Scenario.limited, ["Observe · ask", "Operate · routine", "Paused"]),
      (.several, ["Full", nil, "Full"]),
    ] {
      let model = DeviceModel(core: FakeWindow(scenario))
      let following = Task { await model.followServers() }
      defer { following.cancel() }
      try await until { model.servers != nil }
      #expect(model.servers?.remotes.map(\.access) == said)
    }
  }

  @Test func aSessionThatMayOnlyBeReadOffersNothingAndPresentsNothingItWaitsOn() async throws {
    let core = FakeWindow(.limited)
    core.setDraft("half a thought", version: 0, for: "workstation-key/3")
    let (model, following) = try await opened("workstation-key/3", over: core)
    defer { following.cancel() }
    try await until { model.frame?.bar?.kind == .waiting }
    let frame = try #require(model.frame)
    #expect(frame.tags == ["read-only"])
    #expect(frame.composer == nil)
    #expect(
      frame.withheld == "Read-only access on workstation — ask its owner to allow operating sessions")
    #expect(model.presented == nil, "its approval presents no sheet")
    #expect(frame.bar?.words == "Approval waiting", "and is said to wait")
    #expect(frame.bar?.stop == nil && frame.bar?.review == nil)
    #expect(model.text == "half a thought", "what was being written is kept")

    // Asked all the same, as where the phone has not heard yet, it stands in the banner.
    await model.stop()
    #expect(model.banner == frame.withheld)
  }

  @Test func aSessionPastTheLimitSendsNothingUntilItIsLoweredByOneTap() async throws {
    let core = FakeWindow(.limited)
    let (model, following) = try await opened("laptop-key/5", over: core)
    defer { following.cancel() }
    #expect(model.frame?.tags == ["routine limit"])
    let composer = try #require(model.frame?.composer)
    #expect(!composer.canSend)
    let above = try #require(composer.aboveCeiling)
    #expect(
      above.words == "This session's approval posture (Allow everything) exceeds your routine limit on laptop. Lower "
        + "it to send prompts.")
    #expect(above.lower == "Lower this session to Accept edits")

    model.text = "Try the other rounding"
    let lowering = Task { await model.lowerPosture() }
    try await until { model.lowering }
    await lowering.value
    #expect(!model.lowering)
    try await until { model.frame?.composer?.canSend == true }
    #expect(model.frame?.composer?.aboveCeiling == nil)
    #expect(model.text == "Try the other rounding")
  }

  @Test func aSessionPastTheLimitStillPresentsWhatItWaitsOn() async throws {
    let (model, following) = try await opened("laptop-key/4", over: FakeWindow(.limited))
    defer { following.cancel() }
    try await until { model.presented != nil }
    #expect(model.frame?.composer?.aboveCeiling != nil)
    #expect(model.frame?.bar?.stop == "Stop")
  }

  @Test func aPromptTheServerDoesNotAllowStandsInTheBannerAndItsTextIsBackInTheField() async throws {
    let (model, following) = try await opened("laptop-key/10", over: FakeWindow(.limited))
    defer { following.cancel() }
    model.text = "This is forbidden"
    await model.send()
    #expect(model.banner?.contains("still working under an approval posture above") == true)
    #expect(model.text == "This is forbidden")
    #expect(!model.popped)
  }

  @Test func onlyASubagentHeldToLessThanItsSpawnerSaysItsPosture() async throws {
    for (scenario, tags) in [(FakeCore.Scenario.cappedSubagent, ["Accept edits (capped)"]), (.remoteSubagents, [])] {
      let (model, following) = try await opened("homelab-key/12.7", over: FakeWindow(scenario))
      defer { following.cancel() }
      #expect(model.frame?.tags == tags)
      #expect(model.frame?.composer == nil)
    }
  }

  @Test func aPausedServersSessionsGiveWayToOneRowWithNothingToTry() async throws {
    let core = FakeWindow(.limited)
    let model = ListingModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.listing != nil }
    let listing = try #require(model.listing)
    #expect(listing.withheld.map(\.words) == ["homelab [access paused]"])
    #expect(listing.unreachable.isEmpty)
    #expect(!listing.active.contains { $0.place.hasPrefix("homelab") })
    for row in listing.active {
      #expect((row.settle == nil) == row.place.hasPrefix("workstation"), "\(row.place) settles where it may")
    }

    core.fake.limit("homelab", to: .full)
    try await until { model.listing?.withheld.isEmpty == true }
    #expect(model.listing?.active.contains { $0.place.hasPrefix("homelab") } == true)
  }

  @Test func aSessionOpenAsItsServerPausesThePhoneStaysReadableAndGoesOnByItself() async throws {
    let core = FakeWindow(.paired)
    let (model, following) = try await opened("workstation-key/7", over: core)
    defer { following.cancel() }
    model.text = "And the docs"
    let read = model.conversation
    core.fake.limit("workstation", to: .paused)
    try await until { model.frame?.withheld != nil }
    #expect(
      model.frame?.withheld == "Access to the server is paused, so this session is no longer kept up to date here")
    #expect(model.frame?.tags == ["paused"])
    #expect(model.frame?.composer == nil)
    #expect(model.conversation == read, "what was read stands")

    core.fake.limit("workstation", to: .full)
    try await until { model.frame?.composer?.canSend == true }
    #expect(model.frame?.withheld == nil)
    #expect(model.text == "And the docs")
  }

  @Test func aSessionOpenedWhileItsServerPausesThePhoneSaysWhyAndIsReadOnceItMayBe() async throws {
    let core = FakeWindow(.limited)
    let model = SessionModel(core: core, session: "homelab-key/2")
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { !model.conversation.marks.isEmpty }
    #expect(
      model.conversation.marks.map(\.kind)
        == [.unread(words: "Access to homelab is paused. Its owner can resume it there.", withheld: true)])
    #expect(model.frame?.withheld == nil, "said once, where its conversation would be")
    core.fake.limit("homelab", to: .full)
    try await until { model.conversation.read }
  }

  @Test func theNewSessionScreenSaysWhyNoneMayBeginThereAndKeepsWhatWasWritten() async throws {
    let core = FakeWindow(.limited)
    core.setDraft("half a thought", version: 0, for: FakeOpenedSession.landingDraft)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.landing != nil }
    #expect(
      model.landing?.withheld == "Read-only access on workstation — ask its owner to allow operating sessions")
    #expect(model.landing?.tag == "read-only")
    #expect(model.landing?.models == nil, "nothing is chosen for a session that cannot begin")
    #expect(model.landing?.elsewhere != nil)
    #expect(model.text == "half a thought")
    model.send()
    #expect(model.begun == nil)
  }

  /// The tiles of `model`'s selector as they read, the one chosen marked.
  private func tiles(_ model: NewSessionModel) -> [String] {
    (model.landing?.models?.tiles ?? []).map { "\($0.chosen ? "> " : "")\($0.name), \($0.detail)" }
  }

  @Test func aModeStandsDisabledWhileTheServerLimitsThePhoneAndNothingChosenOrKeptNamesOne() async throws {
    let core = FakeWindow(.acpProvider)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.landing != nil }
    let mode = { model.landing?.models?.sheet.options.first { $0.id == "mode" } }
    #expect(mode()?.whyNotAllowed == nil)
    model.chooseOption("mode", choice: "yolo")
    try await until { tiles(model).last == "> Gemini 3 Pro, Gemini CLI · yolo" }

    // Its server limits it while the sheet is up: the row says why, and what was chosen is chosen without its mode.
    core.fake.limit("workstation", to: .operate)
    try await until { mode()?.whyNotAllowed == "Requires unrestricted access on the server" }
    guard case .select(let choices, "default") = mode()?.control else {
      Issue.record("it does not stand at its own value")
      return
    }
    #expect(choices.allSatisfy { !$0.available })
    #expect(tiles(model) == ["> Gemini 3 Pro, Gemini CLI · default"], "the server's own, and no mode of it claimed")
    model.chooseOption("mode", choice: "auto edit")
    #expect(model.refusedModel == "Requires unrestricted access on the server", "refused all the same")
    model.chooseModel("gemini/flash")
    #expect(model.refusedModel == nil)

    core.fake.limit("workstation", to: .full)
    try await until { mode() == nil && tiles(model).last == "> Gemini 3 Flash, Gemini CLI" }
    model.chooseModel("gemini/pro")
    try await until { mode()?.whyNotAllowed == nil && mode() != nil }
  }

  @Test func aModeKeptBeforeTheLimitIsNoTileOfItsOwn() async throws {
    let model = NewSessionModel(core: FakeWindow(.acpLimited))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.landing != nil }
    #expect(tiles(model) == ["> Gemini 3 Pro, Gemini CLI · default"])
    #expect(model.landing?.tag == "routine limit")
    #expect(model.landing?.canSend == true)
  }

  @Test func theSelectorGoesWhileNoSessionMayBeginAndWhatWasChosenIsThereAfter() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.landing != nil }
    model.chooseModel("claude/haiku-5-5")
    try await until { tiles(model).contains("> Haiku 5.5, Claude") }
    core.fake.limit("workstation", to: .observe)
    try await until { model.landing?.withheld != nil }
    #expect(model.landing?.models == nil)
    core.fake.limit("workstation", to: .full)
    try await until { tiles(model).contains("> Haiku 5.5, Claude") }
  }

  @Test func aSessionIsOfferedToBeginOnlyWhereSomeServerLetsThisPhone() async throws {
    func beginsIn(_ core: FakeWindow) async throws -> BeginsIn {
      var origins = core.landingOrigin().makeAsyncIterator()
      guard case .remote(_, let beginsIn) = await origins.next() else { throw CancellationError() }
      return beginsIn
    }
    let limited = try await beginsIn(FakeWindow(.limited))
    #expect(limited.said == "No new sessions on workstation · read-only")
    #expect(limited.canBegin, "the laptop lets it")
    let alone = FakeWindow(.paired)
    alone.fake.limit("workstation", to: .paused)
    #expect(try await !beginsIn(alone).canBegin)
  }

  @Test func aBeginningItsServerDoesNotAllowOffersNoTryAgain() async throws {
    let core = FakeWindow(.composing)
    let opened = try core.beginSession("A forbidden beginning", newWorktree: false)
    let model = SessionModel(core: core, route: SessionRoute(session: opened.reference), opened: opened)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.conversation.shown.count == 2 }
    guard case .refused(let words, let mayHaveBegun, let tryAgain) = model.conversation.shown.last?.kind else {
      Issue.record("it does not stand refused")
      return
    }
    #expect(words.hasPrefix("Could not create session: "))
    #expect(!mayHaveBegun)
    #expect(tryAgain == nil)
  }

  @Test func theWorkspacePickerSaysWhereDirectoriesMayNotBeRead() async throws {
    let model = WorkspacePickerModel(core: FakeWindow(.limited))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.picker != nil }
    #expect(
      model.picker?.sections.map(\.note) == ["Directory browsing is not allowed on workstation", nil, nil])
  }
}
