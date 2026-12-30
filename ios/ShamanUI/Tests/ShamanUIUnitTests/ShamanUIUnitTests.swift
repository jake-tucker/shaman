import CoreImage
import CoreText
import CryptoKit
import Foundation
import Security
import ShamanCore
import SwiftUI
import Synchronization
import Testing
import UIKit

@testable import ShamanUI

/// A subscription that only counts its cancellations.
private final class CountedSubscription: SubscriptionProtocol {
  let cancelled = Atomic<Int>(0)

  func cancel() {
    cancelled.add(1, ordering: .relaxed)
  }
}

/// A directory of the test's own, gone afterwards.
private func scratch() throws -> URL {
  let directory = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
  try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
  return directory
}

@Suite struct ListenedTests {
  @Test func whatTheListenerHearsIsWhatTheStreamYields() async {
    let subscription = CountedSubscription()
    let stream: AsyncStream<Int> = listened { send in
      send(1)
      return subscription
    }
    var heard = stream.makeAsyncIterator()
    #expect(await heard.next() == 1)
  }

  @Test func onlyTheNewestUnreadValueIsKept() async {
    let subscription = CountedSubscription()
    let stream: AsyncStream<Int> = listened { send in
      for value in 1...3 { send(value) }
      return subscription
    }
    var heard = stream.makeAsyncIterator()
    #expect(await heard.next() == 3)
  }

  @Test func theStreamEndingCancelsTheSubscription() async {
    let subscription = CountedSubscription()
    let following = Task {
      let stream: AsyncStream<Int> = listened { _ in subscription }
      for await _ in stream {}
    }
    following.cancel()
    await following.value
    #expect(subscription.cancelled.load(ordering: .relaxed) == 1)
  }
}

@Suite struct CoreDirectoryTests {
  @Test func theDirectoryIsMadeAndKeptOutOfBackups() throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(named: "Core", in: base)
    let values = try directory.resourceValues(forKeys: [.isDirectoryKey, .isExcludedFromBackupKey])
    #expect(values.isDirectory == true)
    #expect(values.isExcludedFromBackup == true)
    #expect(try CoreDirectory.prepare(named: "Core", in: base) == directory, "made once, found after")
  }

  @Test func aRemovedDirectoryIsGoneWithWhatItHeldAndRemovingNoneIsFine() throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(named: "Scratch", in: base)
    try Data("{}".utf8).write(to: directory.appending(path: "thin-client.json"))
    try CoreDirectory.remove(named: "Scratch", in: base)
    #expect(!FileManager.default.fileExists(atPath: directory.path(percentEncoded: false)))
    try CoreDirectory.remove(named: "Scratch", in: base)
  }
}

/// Opens a `LiveCore` in `directory` using the simulator's post-quantum Secure Enclave and an in-memory blob store
/// (the unhosted package test bundle has no Keychain entitlement).
private func openLiveCore(
  in directory: URL,
  store: MemoryPhoneBlobStore = MemoryPhoneBlobStore()
) throws -> LiveCore {
  try LiveCore(
    directory: directory, enclave: ApplePhoneEnclaveBridge(), store: store, legacyKeychainAccount: nil)
}

@Suite struct KeyPolicyTests {
  /// The access control a key is made under, compared whole with others by the Security framework's own equality.
  @Test func theKeyIsMadeForSigningAloneAfterTheFirstUnlockOnThisPhone() throws {
    func control(_ accessibility: CFString, _ flags: SecAccessControlCreateFlags) throws -> SecAccessControl {
      try #require(SecAccessControlCreateWithFlags(nil, accessibility, flags, nil))
    }
    let madeUnder = try KeyPolicy.accessControl()
    let afterFirstUnlock = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    #expect(CFEqual(madeUnder, try control(afterFirstUnlock, [.privateKeyUsage])))
    for other in [
      try control(afterFirstUnlock, [.privateKeyUsage, .userPresence]),
      try control(afterFirstUnlock, [.privateKeyUsage, .biometryAny]),
      try control(afterFirstUnlock, [.privateKeyUsage, .devicePasscode]),
      try control(kSecAttrAccessibleWhenUnlockedThisDeviceOnly, [.privateKeyUsage]),
      try control(kSecAttrAccessibleAfterFirstUnlock, [.privateKeyUsage]),
    ] {
      #expect(!CFEqual(madeUnder, other), "\(other)")
    }
  }
}

@Suite struct OpeningTests {
  @Test func aFreshCoreOpensWithDeferredIdentityCreation() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(in: base)
    let store = MemoryPhoneBlobStore()
    guard
      case .core(let core) = Opening.open(
        in: directory, enclave: ApplePhoneEnclaveBridge(), store: store, legacyKeychainAccount: nil)
    else {
      Issue.record("the core did not open")
      return
    }
    var heard = core.thisDevice().makeAsyncIterator()
    let device = try #require(await heard.next())
    #expect(device.identityState == .absent)
    #expect(device.identityStatus == "No identity created yet")
    #expect(device.fingerprint.isEmpty)
  }

  @Test func aMissingKeychainItemOffersGuardedRecoveryWithoutDiscardingRecords() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(in: base)
    let store = MemoryPhoneBlobStore()
    let custody = PhoneIdentityCustody(
      directory: directory.path(percentEncoded: false), bridge: ApplePhoneEnclaveBridge(), store: store)
    let initial = try custody.loadOrCreate()
    try Data(#"[{"name":"laptop"}]"#.utf8).write(to: directory.appending(path: "remotes.json"))

    let emptyStore = MemoryPhoneBlobStore()
    let opening = Opening.open(
      in: directory, enclave: ApplePhoneEnclaveBridge(), store: emptyStore, legacyKeychainAccount: nil)
    guard case .keyRefused(let message) = opening else {
      Issue.record("expected keyRefused when Keychain item is missing, got \(opening)")
      return
    }
    #expect(message.contains("missing from the Keychain"))
    #expect(
      FileManager.default.fileExists(atPath: directory.appending(path: "remotes.json").path(percentEncoded: false)),
      "records stay intact until explicit recovery")

    guard
      case .core(let recovered) = Opening.recoverAndOpen(
        in: directory, enclave: ApplePhoneEnclaveBridge(), store: emptyStore, legacyKeychainAccount: nil)
    else {
      Issue.record("guarded recovery failed")
      return
    }
    var heard = recovered.thisDevice().makeAsyncIterator()
    let device = try #require(await heard.next())
    #expect(device.fingerprint.count == 64)
    #expect(device.fingerprint != initial.fingerprint())
    #expect(device.pairAgain != nil)
    #expect(
      !FileManager.default.fileExists(atPath: directory.appending(path: "remotes.json").path(percentEncoded: false)))
  }
}

@Suite struct LiveCoreTests {
  @Test func aNewPhoneIsFirstOfferedAsIPhoneAndARefusalIsInTheCoresWords() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let core = try openLiveCore(in: try CoreDirectory.prepare(in: base))
    var heard = core.thisDevice().makeAsyncIterator()
    #expect(await heard.next()?.name == "iPhone")

    await #expect(throws: ActError.Invalid(message: "A name needs something other than spaces")) {
      try await core.renameDevice("   ")
    }
    try await core.renameDevice("Pocket")
    #expect(await heard.next()?.name == "Pocket")
  }

  @Test func recordsOfARecoveredIdentityAreClearedUnderTheNewOneAndTheNameStays() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(in: base)
    let firstStore = MemoryPhoneBlobStore()
    let firstCustody = PhoneIdentityCustody(
      directory: directory.path(percentEncoded: false), bridge: ApplePhoneEnclaveBridge(), store: firstStore)
    let before = try firstCustody.loadOrCreate()
    let lost = try openLiveCore(in: directory, store: firstStore)
    try await lost.renameDevice("Pocket")
    try Data(#"[{"name":"laptop"}]"#.utf8).write(to: directory.appending(path: "remotes.json"))

    let newStore = MemoryPhoneBlobStore()
    guard
      case .core(let core) = Opening.recoverAndOpen(
        in: directory, enclave: ApplePhoneEnclaveBridge(), store: newStore, legacyKeychainAccount: nil)
    else {
      Issue.record("expected guarded recovery to open core")
      return
    }
    var device = core.thisDevice().makeAsyncIterator()
    let after = try #require(await device.next())
    #expect(after.name == "Pocket")
    #expect(after.fingerprint != before.fingerprint())
    #expect(after.pairAgain != nil)
    #expect(
      !FileManager.default.fileExists(atPath: directory.appending(path: "remotes.json").path(percentEncoded: false)))
    try await core.dismissPairAgain()
    #expect(await device.next()?.pairAgain == nil)
  }

  @Test func aTurnsWorkAndAnActivitysDetailCrossFromTheCoreThroughTheirStreams() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let core = try openLiveCore(in: try CoreDirectory.prepare(in: base))
    // A Session on a Remote the phone does not hold is never read, so what is attached to it says it is gone at once.
    let session = core.window().openSession("nobody/\(UUID().uuidString.lowercased())")
    defer { session.close() }
    var work = session.work(UUID().uuidString.lowercased()).makeAsyncIterator()
    #expect(await work.next()?.empty == "This turn is no longer in the session")
    var detail = session.detail(UUID().uuidString.lowercased()).makeAsyncIterator()
    #expect(await detail.next()?.sections.first?.body == "This is no longer in the session")
  }
}

@Suite struct RunningTimeTests {
  private let now = Date(timeIntervalSince1970: 1_000_000)

  @Test func aDurationReadsSecondsThenMinutesThenHoursAndTheMinutesPastThem() {
    #expect(RunningTime.duration(since: now.addingTimeInterval(-42), now: now) == "42s")
    #expect(RunningTime.duration(since: now.addingTimeInterval(-252), now: now) == "4m")
    #expect(RunningTime.duration(since: now.addingTimeInterval(-(2 * 3_600 + 5 * 60)), now: now) == "2h 5m")
  }

  @Test func theCompactTimeReadsNowThenMinutesHoursOrDays() {
    #expect(RunningTime.compact(since: now.addingTimeInterval(-59), now: now) == "now")
    #expect(RunningTime.compact(since: now.addingTimeInterval(-60), now: now) == "1m")
    #expect(RunningTime.compact(since: now.addingTimeInterval(-3 * 3_600), now: now) == "3h")
    #expect(RunningTime.compact(since: now.addingTimeInterval(-9 * 86_400), now: now) == "9d")
  }

  @Test func theBarsTimeReadsSecondsThenPaddedMinutesThenHours() {
    #expect(RunningTime.working(since: now.addingTimeInterval(-42), now: now) == "42s")
    #expect(RunningTime.working(since: now.addingTimeInterval(-74), now: now) == "1m 14s")
    #expect(RunningTime.working(since: now.addingTimeInterval(-(3_600 + 2 * 60 + 3)), now: now) == "1h 02m 03s")
  }

  @Test func aStartInTheFutureReadsAsNoTimeAtAll() {
    let later = now.addingTimeInterval(90)
    #expect(RunningTime.working(since: later, now: now) == "0s")
    #expect(RunningTime.duration(since: later, now: now) == "0s")
    #expect(RunningTime.compact(since: later, now: now) == "now")
  }
}

@Suite struct IconFontTests {
  @Test @MainActor func drawingAGlyphRegistersTheBundledFontWhichDrawsTheCoresGlyphs() throws {
    let renderer = ImageRenderer(content: Glyph(glyph: "\u{f06a9}"))
    #expect(renderer.uiImage != nil, "a glyph is drawn")
    let name = try #require(IconFont.name, "the bundled font registered as the glyph was drawn")
    // CoreText answers registering it again with its being registered already.
    let file = try #require(IconFont.file)
    var error: Unmanaged<CFError>?
    #expect(!CTFontManagerRegisterFontsForURL(file as CFURL, .process, &error))
    #expect(
      error.map { CFErrorGetCode($0.takeRetainedValue()) } == CTFontManagerError.alreadyRegistered.rawValue,
      "registered with CoreText for this process")
    let font = try #require(UIFont(name: name, size: 17))
    // The Sidekick Icon, the plain folder, and a Checkout State's branch.
    for glyph in ["\u{f06a9}", "\u{ea83}", "\u{ec6f}"] {
      let units = Array(glyph.utf16)
      var glyphs = [CGGlyph](repeating: 0, count: units.count)
      #expect(CTFontGetGlyphsForCharacters(font as CTFont, units, &glyphs, units.count), "draws \(glyph)")
    }
  }

  @Test func theFontIsRegisteredOnceHoweverOftenItIsAskedFor() {
    #expect(IconFont.name == IconFont.name)
    #expect(IconFont.name != nil)
  }
}

@Suite @MainActor struct NoticeModelTests {
  /// Waits until the model's notice stands as `shown` looks for.
  private func notice(of model: NoticeModel, until shown: (Notice?) -> Bool) async throws -> Notice? {
    for _ in 0..<200 {
      if shown(model.notice) { return model.notice }
      try await Task.sleep(for: .milliseconds(10))
    }
    Issue.record("the notice never stood as looked for")
    return model.notice
  }

  @Test func aNoticeStandsUntilTappedAwayAndIsNeverSaidAgain() async throws {
    let core = FakeWindow(.releases)
    let model = NoticeModel(core: core, stands: .seconds(3600))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    let said = try await notice(of: model) { $0 != nil }
    #expect(said?.words == "workstation runs a newer Shaman; some things may not show")
    model.dismiss()
    #expect(model.notice == nil)
    // Followed afresh, the core says it no more.
    let again = NoticeModel(core: core, stands: .seconds(3600))
    let refollowing = Task { await again.follow() }
    defer { refollowing.cancel() }
    try await Task.sleep(for: .milliseconds(100))
    #expect(again.notice == nil)
  }

  @Test func aNoticeGoesByItselfOnceItHasStoodAWhileOnScreen() async throws {
    let model = NoticeModel(core: FakeWindow(.releases), stands: .milliseconds(50))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    _ = try await notice(of: model) { $0 != nil }
    model.appeared()
    _ = try await notice(of: model) { $0 == nil }
  }

  @Test func aNoticeNoBannerShowsIsNeverSeenForItAndItsWhileRunsOnlyOnScreen() async throws {
    let core = FakeWindow(.releases)
    let model = NoticeModel(core: core, stands: .milliseconds(300))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    _ = try await notice(of: model) { $0 != nil }
    // Beneath a sheet, no banner shows it, however long it waits.
    try await Task.sleep(for: .milliseconds(500))
    #expect(model.notice != nil)
    // Shown a while, then covered: the while it stood is kept, and runs on only once it shows again.
    model.appeared()
    try await Task.sleep(for: .milliseconds(150))
    model.disappeared()
    try await Task.sleep(for: .milliseconds(400))
    #expect(model.notice != nil, "not seen while covered")
    model.appeared()
    _ = try await notice(of: model) { $0 == nil }
    var heard = core.notices().makeAsyncIterator()
    #expect(await heard.next() == .some(nil), "and seen once it had stood its while on screen")
  }

  @Test func theLiveCoreSaysNothingOfItsOwnAccordAsItOpens() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let core = try openLiveCore(in: try CoreDirectory.prepare(in: base))
    var heard = core.window().notices().makeAsyncIterator()
    let first = await heard.next()
    #expect(first == .some(nil))
  }
}

@Suite @MainActor struct ListingModelTests {
  @Test func anActsFailureStandsInTheBannerUntilTappedAway() async {
    let model = ListingModel(core: FakeWindow(.paired), failureStands: .seconds(3600))
    await model.settle("a session no longer listed")
    #expect(model.failure == "That session is no longer listed")
    model.dismissFailure()
    #expect(model.failure == nil)
  }

  @Test func anActsFailureGoesByItselfOnceItHasStoodAWhile() async throws {
    let model = ListingModel(core: FakeWindow(.paired), failureStands: .milliseconds(50))
    await model.settle("a session no longer listed")
    #expect(model.failure != nil)
    try await Task.sleep(for: .milliseconds(400))
    #expect(model.failure == nil)
  }

  @Test func anActThatSucceedsClearsAFailureStanding() async {
    let model = ListingModel(core: FakeWindow(.paired), failureStands: .seconds(3600))
    var confirmed = false
    await model.settle("a session no longer listed") { confirmed = true }
    #expect(!confirmed)
    await model.settle("workstation-key/1") { confirmed = true }
    #expect(confirmed)
    #expect(model.failure == nil)
  }

  /// Waits until the model's listing shows what `shown` looks for.
  private func listing(of model: ListingModel, until shown: (Listing) -> Bool) async throws -> Listing {
    for _ in 0..<200 {
      if let listing = model.listing, shown(listing) { return listing }
      try await Task.sleep(for: .milliseconds(10))
    }
    Issue.record("the listing never showed what was looked for")
    return try #require(model.listing)
  }

  @Test func anUnreachableRemotesRowIsTheOneTheListingHoldsNowAndGoesWithIt() async throws {
    let core = FakeWindow(.unreachable)
    let model = ListingModel(core: core, failureStands: .seconds(3600))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    let listing = try await listing(of: model) { !$0.unreachable.isEmpty }
    let remote = try #require(listing.unreachable.first).remote
    #expect(model.unreachable(remote)?.words == "homelab unreachable")

    try await core.device.tryAgain(remote)
    _ = try await self.listing(of: model) { $0.unreachable.isEmpty }
    #expect(model.unreachable(remote) == nil, "the sheet it opened goes with it")
  }

  @Test func aSearchIsHandedToTheCoreWhichAnswersWithWhatItFound() async throws {
    let model = ListingModel(core: FakeWindow(.paired), failureStands: .seconds(3600))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    model.search("zsh")
    let found = try await listing(of: model) { $0.found != nil }.found
    #expect(found?.map(\.session) == ["workstation-key/7"])
    model.search("")
    _ = try await listing(of: model) { $0.found == nil }
  }

  @Test func aScopeChosenIsHandedToTheCoreWhichNarrowsTheListing() async throws {
    let model = ListingModel(core: FakeWindow(.several), failureStands: .seconds(3600))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    let menu = try await listing(of: model) { _ in true }
    let laptop = try #require(menu.scopes.flatMap(\.choices).first { $0.words == "All of laptop" })
    model.narrow(laptop.scope)
    let narrowed = try await listing(of: model) { $0.title == "laptop" }
    #expect(narrowed.active.allSatisfy { $0.place.hasPrefix("laptop · ") })
    #expect(model.failure == nil)
  }
}

@Suite struct ConversationTests {
  private func item(_ id: String, _ text: String) -> ConversationItem {
    ConversationItem(id: id, kind: .error(text: text))
  }

  @Test func theWholeIsTakenAndThenEachChangeReplacesItsItemsByIdInTheOrderSaid() {
    var conversation = Conversation()
    conversation.take(.whole(items: [item("loading", "…")]))
    #expect(conversation.shown == [item("loading", "…")])

    conversation.take(.changed(items: [item("a", "one"), item("b", "two")], order: ["a", "b"]))
    #expect(conversation.shown == [item("a", "one"), item("b", "two")], "the loading mark gave way to the whole")

    conversation.take(.changed(items: [item("b", "two, longer")], order: ["a", "b"]))
    #expect(conversation.shown == [item("a", "one"), item("b", "two, longer")], "only the item that changed moved")

    conversation.take(.changed(items: [], order: ["b"]))
    #expect(conversation.shown == [item("b", "two, longer")], "an item left out of the order is gone")
    conversation.take(.changed(items: [], order: ["b", "a"]))
    #expect(conversation.shown == [item("b", "two, longer")], "and stays gone")
  }

  @Test func theLoadingMarkAndWhyItCannotBeReadStandOverTheConversationNotInIt() {
    var conversation = Conversation()
    let loading = ConversationItem(id: "loading", kind: .loading(words: "Loading"))
    conversation.take(.whole(items: [loading]))
    #expect(conversation.rows.isEmpty)
    #expect(conversation.marks == [loading])
    #expect(!conversation.read)

    conversation.take(.whole(items: [item("a", "one"), item("b", "two")]))
    #expect(conversation.rows == [item("a", "one"), item("b", "two")])
    #expect(conversation.marks.isEmpty)
    #expect(conversation.read)
  }
}

@Suite struct ConversationGeometryTests {
  private let spacing = ConversationGeometry.spacing
  private let margin = ConversationGeometry.margin
  private let guess = ConversationGeometry.guess

  private func geometry(_ heights: [CGFloat]) -> ConversationGeometry {
    var geometry = ConversationGeometry()
    geometry.take(heights.indices.map { "row\($0)" })
    for (index, height) in heights.enumerated() {
      geometry.measured("row\(index)", at: height, foot: 0)
    }
    return geometry
  }

  @Test func rowsStandOneBelowAnotherAsTheyMeasuredAndAsGuessedWhereTheyHaveNot() {
    var geometry = geometry([40, 300])
    geometry.take(["row0", "row1", "row2"])
    #expect(geometry.frame(of: 0, width: 100) == CGRect(x: 0, y: margin, width: 100, height: 40))
    #expect(geometry.frame(of: 1, width: 100).minY == margin + 40 + spacing)
    #expect(geometry.frame(of: 2, width: 100).height == guess, "not yet drawn, so guessed")
    #expect(geometry.height == margin + 40 + spacing + 300 + spacing + guess + margin)
    #expect(geometry.measured("row1") && !geometry.measured("row2"))
  }

  @Test func theRowsBetweenTwoDepthsAreThoseStandingAtLeastPartlyBetweenThem() {
    let geometry = geometry([100, 100, 100, 100])
    // Rows stand at 8, 120, 232 and 344, each 100 tall.
    #expect(geometry.rows(between: 0, and: 50) == 0..<1)
    #expect(geometry.rows(between: 150, and: 250) == 1..<3)
    #expect(geometry.rows(between: 1000, and: 2000).isEmpty)
  }

  @Test func aRowEndingAboveWhatTheReaderSeesMovesItByAsMuchAsItChanged() {
    var geometry = geometry([100, 100, 100])
    // The reader sees from 300 down to 600: the first row ends at 108, above it.
    #expect(geometry.measured("row0", at: 350, foot: 600) == 250)
    #expect(geometry.frame(of: 2, width: 1).minY == margin + 350 + spacing + 100 + spacing)
    #expect(geometry.measured("row0", at: 50, foot: 600) == -300, "shrinking moves it back as far")
  }

  @Test func aRowFirstDrawnAtTheTopOfWhatTheReaderSeesKeepsWhatStandsBelowItStill() {
    var geometry = ConversationGeometry()
    geometry.take(["new", "seen"])
    geometry.measured("seen", at: 400, foot: 0)
    // Scrolling up, the row not yet drawn comes into sight at the top, guessed, its foot at 128.
    #expect(geometry.measured("new", at: 900, foot: 500) == 900 - guess)
  }

  @Test func aRowRunningOnPastWhatTheReaderSeesGrowsBeneathThemAndMovesNothing() {
    var geometry = geometry([100, 2000])
    // The reader is within the long last row, which streams on below the foot of what they see.
    #expect(geometry.measured("row1", at: 2400, foot: 1200) == 0)
    #expect(geometry.height == margin + 100 + spacing + 2400 + margin)
  }

  @Test func aRowBelowWhatTheReaderSeesMovesNothing() {
    var geometry = geometry([100, 100])
    #expect(geometry.measured("row1", at: 500, foot: 150) == 0)
  }

  @Test func rowsNamedAGapStandByItAndTheRestByTheListsOwn() {
    var geometry = geometry([40, 300, 20])
    geometry.take(["row0", "row1", "row2"], gaps: ["row1": 27])
    #expect(geometry.frame(of: 1, width: 1).minY == margin + 40 + 27)
    #expect(geometry.frame(of: 2, width: 1).minY == margin + 40 + 27 + 300 + spacing)
    #expect(geometry.height == margin + 40 + 27 + 300 + spacing + 20 + margin)
    #expect(geometry.rows(between: 0, and: margin + 40 + 27) == 0..<1, "the gap is neither row's")
  }

  @Test func aGapChangingAboveWhatTheReaderSeesMovesItByAsMuch() {
    var geometry = geometry([100, 100, 500])
    let ids = geometry.ids
    // The reader sees down to 400, inside the last row, which stands at 232.
    #expect(geometry.take(ids, gaps: ["row1": 15], foot: 400) == 3)
    #expect(geometry.frame(of: 2, width: 1).minY == 235)
    // More of the last row making another kind of it as another comes beneath it.
    #expect(geometry.take(ids + ["row3"], gaps: ["row1": 15, "row2": 27, "row3": 14], foot: 400) == 15)
    #expect(geometry.frame(of: 3, width: 1).minY == margin + 100 + 15 + 100 + 27 + 500 + 14)
    #expect(geometry.take(ids, gaps: ["row1": 15, "row2": 27], foot: 400) == 0, "a row leaving below moves nothing")
    #expect(geometry.take(ids, gaps: ["row1": 15, "row2": 14], foot: 120) == 0, "nor does a gap below")
  }

  @Test func anIdThatLeavesAndComesBackNamesAnotherRowAndStandsAtNothingTheFirstMeasured() {
    var geometry = geometry([100, 40])
    // What joined the block above it left, some way through measuring shorter.
    #expect(geometry.reported("row1", 20, at: 0) == nil)
    geometry.take(["row0"])
    #expect(geometry.reported("row1", 30, at: 0.1) == nil, "said late, by a row that left")
    #expect(geometry.measured("row1", at: 30, foot: 0) == 0)
    geometry.take(["row0", "row1"])
    #expect(!geometry.measured("row1"), "another block, not yet measured")
    #expect(geometry.settled(at: 5).isEmpty, "and nothing of the first waits")
  }

  @Test func aRowNotYetMeasuredOrGrowingStandsAtWhatItMeasuresAtOnce() {
    var geometry = ConversationGeometry()
    geometry.take(["a"])
    #expect(geometry.reported("a", 0, at: 0) == 0, "first measured empty, as Textual first draws")
    geometry.measured("a", at: 0, foot: 0)
    #expect(geometry.reported("a", 280, at: 0.01) == 280)
    geometry.measured("a", at: 280, foot: 0)
    #expect(geometry.reported("a", 280, at: 0.02) == nil, "as it stands")
    #expect(geometry.reported("gone", 50, at: 0.02) == nil, "no such row")
  }

  @Test func aRowMeasuringShorterStandsAsItIsUntilItHasMeasuredSoAWhile() {
    var geometry = geometry([400])
    // Drawn again, Textual passes through empty and in between on its way back to 400: none of it stands.
    #expect(geometry.reported("row0", 0, at: 10) == nil)
    #expect(geometry.reported("row0", 280, at: 10.05) == nil)
    #expect(geometry.reported("row0", 400, at: 10.1) == nil, "back as it was")
    #expect(geometry.nextSettling == nil)
    #expect(geometry.settled(at: 20).isEmpty)

    // Its words replaced by fewer, it measures 150 and stays so: once it has for a while, it stands at 150.
    #expect(geometry.reported("row0", 150, at: 30) == nil)
    #expect(geometry.nextSettling == 30 + ConversationGeometry.settling)
    #expect(geometry.settled(at: 30.1).isEmpty, "not yet")
    #expect(geometry.reported("row0", 150, at: 30.2) == nil, "the same again starts no new while")
    let settled = geometry.settled(at: 30 + ConversationGeometry.settling)
    #expect(settled.map(\.id) == ["row0"] && settled.map(\.height) == [150])
    #expect(geometry.nextSettling == nil)
  }

  @Test func aRowShorterThenTallerAgainBeforeItSettlesStandsTaller() {
    var geometry = geometry([400])
    #expect(geometry.reported("row0", 100, at: 0) == nil)
    #expect(geometry.reported("row0", 120, at: 0.2) == nil, "shorter still, but other: its while begins again")
    #expect(geometry.settled(at: 0.35).isEmpty)
    #expect(geometry.reported("row0", 500, at: 0.4) == 500, "grown, at once")
    #expect(geometry.settled(at: 5).isEmpty, "and nothing shorter waits")
  }

  @Test func whatWasMeasuredIsKeptForTheRowsStillHeldAndForgottenForTheRest() {
    var geometry = geometry([100, 200])
    geometry.take(["row1", "row2"])
    #expect(geometry.frame(of: 0, width: 1).height == 200)
    #expect(geometry.frame(of: 1, width: 1).height == guess)
    geometry.take(["row0", "row1"])
    #expect(!geometry.measured("row0"), "it left, so what it measured went with it")
  }

  /// What `row0` and `row1` stand at.
  private func heights(_ geometry: ConversationGeometry) -> [CGFloat] {
    ["row0", "row1"].map(geometry.height(of:))
  }

  @Test func whatTheRowsMeasuredAcrossAWidthStandsAgainAsItIsComeBackTo() {
    var geometry = geometry([40, 300])
    geometry.stand(across: 400)
    #expect(heights(geometry) == [40, 300], "the first width it stands across")
    #expect(geometry.reported("row1", 20, at: 0) == nil, "shorter, and waiting to be sure of it")
    geometry.stand(across: 600)
    #expect(heights(geometry) == [guess, guess], "measured anew")
    #expect(geometry.settled(at: 9).isEmpty, "with nothing waiting that another width measured")
    geometry.measured("row1", at: 200, foot: 0)
    geometry.stand(across: 600)
    #expect(heights(geometry) == [guess, 200], "the same width changes nothing")
    geometry.stand(across: 400)
    #expect(heights(geometry) == [40, 300])
    #expect(geometry.height == margin + 40 + spacing + 300 + margin, "one below another again")
    geometry.measured("row0", at: 60, foot: 0)
    geometry.stand(across: 600)
    #expect(heights(geometry) == [guess, 200])
    geometry.stand(across: 400)
    #expect(heights(geometry) == [60, 300], "as it last measured there")
  }

  @Test func theHeightsOfTheLastEightWidthsAreKept() {
    var geometry = geometry([40, 300])
    for width in 400...408 {
      geometry.stand(across: width)
      geometry.measured("row0", at: CGFloat(width), foot: 0)
    }
    geometry.stand(across: 400)
    #expect(geometry.height(of: "row0") == 400, "eight widths on, through which it was kept")
    // Put by again, and eight others after it.
    for width in 500...507 {
      geometry.stand(across: width)
    }
    geometry.stand(across: 508)
    geometry.stand(across: 400)
    #expect(!geometry.measured("row0"))
    geometry.stand(across: 507)
    geometry.measured("row0", at: 70, foot: 0)
    geometry.stand(across: 508)
    geometry.forgetOtherWidths()
    geometry.stand(across: 507)
    #expect(!geometry.measured("row0"), "nor what is forgotten")
  }

  @Test func aRowThatLeftHasMeasuredNothingAcrossAnyWidth() {
    var geometry = geometry([40, 300])
    geometry.stand(across: 400)
    geometry.stand(across: 600)
    geometry.take(["row1"])
    geometry.take(["row0", "row1"])
    geometry.stand(across: 400)
    #expect(heights(geometry) == [guess, 300], "its id came back, naming another block")
  }

  @Test func aPlaceIsARowHowFarThroughItAndHowFarAboveItBetweenRows() throws {
    var geometry = geometry([100, 400, 100])
    #expect(ConversationGeometry().place(at: 0) == nil, "no rows, no place")
    // The second row stands from 120 to 520.
    let within = try #require(geometry.place(at: 220))
    #expect(within == ConversationPlace(row: "row1", share: 0.25, above: 0))
    let between = try #require(geometry.place(at: 115))
    #expect(between == ConversationPlace(row: "row1", share: 0, above: 5))
    let head = try #require(geometry.place(at: -60))
    #expect(head == ConversationPlace(row: "row0", share: 0, above: 68), "pulled down past the head")
    for (place, depth) in [(within, 220), (between, 115), (head, -60)] as [(ConversationPlace, CGFloat)] {
      #expect(geometry.depth(of: place) == depth, "where it was taken")
    }

    geometry.measured("row0", at: 300, foot: 0)
    geometry.measured("row1", at: 200, foot: 0)
    // The second row stands from 320 to 520.
    #expect(geometry.depth(of: within) == 370, "a quarter through it still")
    #expect(geometry.depth(of: between) == 315, "five points above it still")
    geometry.take(["row0", "row2"])
    #expect(geometry.depth(of: within) == nil, "its row left")
  }

  @Test func whereARowHasNoHeightThePlaceIsInOneThatDoes() throws {
    let geometry = geometry([100, 0, 100])
    #expect(try #require(geometry.place(at: 120)).row == "row2")
  }
}

/// The conversation's collection view, 400 by 800, holding `count` rows of plain words each as tall as `height`,
/// laid out and standing at its foot.
@MainActor private func conversationList(rows count: Int, height: CGFloat = 60) -> (
  view: FootCollectionView, follower: ConversationFollower
) {
  let follower = ConversationFollower()
  follower.configuration = { _ in
    UIHostingConfiguration { Color.clear.frame(height: height) }.margins(.all, 0)
  }
  let view = follower.makeView()
  view.frame = CGRect(x: 0, y: 0, width: 400, height: 800)
  follower.take(
    (0..<count).map { .item(ConversationItem(id: "\($0)", kind: .error(text: "row \($0)"))) })
  for _ in 0..<4 {
    view.layoutIfNeeded()
  }
  return (view, follower)
}

@Suite @MainActor struct ConversationListTests {
  @Test func itOpensAtItsFootAndFollowsWhatGrowsThere() {
    let (view, follower) = conversationList(rows: 40)
    #expect(follower.following)
    #expect(view.distanceToFoot < 1, "at the foot")
    follower.take(
      (0..<45).map { .item(ConversationItem(id: "\($0)", kind: .error(text: "row \($0)"))) })
    for _ in 0..<4 {
      view.layoutIfNeeded()
    }
    #expect(follower.following)
    #expect(view.distanceToFoot < 1, "still at the foot, below the rows that came")
  }

  @Test func aScrollAwayByAnyHandLeavesTheFoot() {
    let (view, follower) = conversationList(rows: 40)
    view.setContentOffset(CGPoint(x: 0, y: view.contentOffset.y - 500), animated: false)
    view.layoutIfNeeded()
    #expect(!follower.following, "the app or the system scrolled up")
    #expect(view.distanceToFoot > 400, "and the list stays where it was taken")

    let (other, otherFollower) = conversationList(rows: 40)
    other.scrollToItem(at: IndexPath(item: 3, section: 0), at: .top, animated: false)
    other.layoutIfNeeded()
    #expect(!otherFollower.following, "a row scrolled to, as VoiceOver's focus moving brings it")
    #expect(other.distanceToFoot > 400)
  }

  @Test func voiceOversPageScrollMovesAPageAndLeavesTheFootOrComesBackToIt() {
    let (view, follower) = conversationList(rows: 40)
    #expect(!view.accessibilityScroll(.up), "nothing below the foot")
    #expect(view.accessibilityScroll(.down))
    #expect(!follower.following)
    #expect(view.distanceToFoot > 300)
    // Paging down again comes to the foot, however the rows drawn on the way measured.
    for _ in 0..<3 where !follower.following {
      #expect(view.accessibilityScroll(.up))
      view.layoutIfNeeded()
    }
    #expect(follower.following, "back at the foot")
    #expect(view.distanceToFoot < 1)
  }

  @Test func comingToRestNearTheFootFollowsItAgain() {
    let (view, follower) = conversationList(rows: 40)
    follower.scrollViewWillBeginDragging(view)
    view.contentOffset.y -= 30
    follower.scrollViewDidEndDragging(view, willDecelerate: false)
    #expect(follower.following, "within a few lines of the foot")

    follower.scrollViewWillBeginDragging(view)
    view.contentOffset.y -= 300
    follower.scrollViewDidEndDragging(view, willDecelerate: false)
    #expect(!follower.following, "a screen's worth above it")
  }
}

@Suite struct ReadingSidesTests {
  private func sides(across width: CGFloat, _ leading: CGFloat = 20, _ trailing: CGFloat = 20) -> ReadingSides {
    ReadingSides(across: width, margins: EdgeInsets(top: 0, leading: leading, bottom: 0, trailing: trailing))
  }

  @Test func itStandsByTheContainersMarginsAndNeverNearerAnEdgeThanEightPoints() {
    #expect(sides(across: 402, 16, 16) == ReadingSides(leading: 16, trailing: 16))
    #expect(sides(across: 382, 20, 0) == ReadingSides(leading: 20, trailing: 8))
    #expect(sides(across: 382, 0, 20) == ReadingSides(leading: 8, trailing: 20))
  }

  @Test func itIsAtMost700PointsWideInTheMiddleOfItsColumnWhicheverSideTheBarStandsAt() {
    #expect(sides(across: 740) == ReadingSides(leading: 20, trailing: 20))
    #expect(sides(across: 832) == ReadingSides(leading: 66, trailing: 66))
    #expect(sides(across: 867, 0, 20) == ReadingSides(leading: 83, trailing: 84), "on whole points")
    for width: CGFloat in [831.9999999999999, 832.0000000000001] {
      #expect(sides(across: width).leading == 66, "a hair less or more moves nothing")
      #expect(abs(sides(across: width).trailing - 66) < 0.001)
    }
    for width in stride(from: CGFloat(300), through: 1200, by: 0.5) {
      let sides = sides(across: width, 0, 20)
      #expect(width - sides.leading - sides.trailing <= 700)
      #expect(sides.leading >= 8 && sides.trailing >= 20)
    }
  }
}

@Suite @MainActor struct ConversationSidesTests {
  private func layOut(_ view: UIView) {
    for _ in 0..<4 {
      view.layoutIfNeeded()
    }
  }

  private func rows(of view: UICollectionView) -> [CGRect] {
    view.visibleCells.map(\.frame)
  }

  @Test func theRowsStandByTheSidesAndTheListAcrossItsWholeColumn() {
    let (view, follower) = conversationList(rows: 40)
    #expect(rows(of: view).allSatisfy { $0.minX == 8 && $0.maxX == 392 }, "no margins, and so the least")
    follower.margins = EdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 0)
    layOut(view)
    #expect(!rows(of: view).isEmpty)
    #expect(rows(of: view).allSatisfy { $0.minX == 20 && $0.maxX == 392 })
    #expect(view.contentSize.width == 400)
    #expect(follower.following && view.distanceToFoot < 1, "at its foot still")
  }

  @Test func rightToLeftTheLeadingSideIsTheRight() {
    let (view, follower) = conversationList(rows: 40)
    view.semanticContentAttribute = .forceRightToLeft
    follower.margins = EdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 0)
    layOut(view)
    #expect(!rows(of: view).isEmpty)
    #expect(rows(of: view).allSatisfy { $0.minX == 8 && $0.maxX == 380 })
  }

  @Test func aListWiderThanItReadsStandsItsRowsInTheMiddle() {
    let (view, _follower) = conversationList(rows: 40)
    defer { withExtendedLifetime(_follower) {} }
    view.frame.size.width = 832
    layOut(view)
    #expect(!rows(of: view).isEmpty)
    #expect(rows(of: view).allSatisfy { $0.minX == 66 && $0.width == 700 })
    #expect(rows(of: view).allSatisfy { $0.height == 60 })
  }

  @Test func theRowsMeasureAnewAsTheyComeToStandAcrossAnotherWidthAndNotOtherwise() {
    let (view, follower) = conversationList(rows: 8)
    follower.report("item:0", 200)
    follower.margins = EdgeInsets(top: 0, leading: 20, bottom: 0, trailing: 0)
    layOut(view)
    #expect(rows(of: view).count == 8)
    #expect(rows(of: view).allSatisfy { $0.height == 60 }, "the one that stood taller among them")

    follower.report("item:0", 200)
    follower.margins = EdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 20)
    layOut(view)
    #expect(follower.geometry.height(of: "item:0") == 200, "as wide as it was, nearer the other side")
    #expect(rows(of: view).allSatisfy { $0.minX == 8 && $0.maxX == 380 })

    view.frame.size.width = 800
    layOut(view)
    #expect(rows(of: view).allSatisfy { $0.height == 60 }, "across a wider list")
    follower.report("item:0", 200)
    view.frame.size.width = 860
    layOut(view)
    #expect(follower.geometry.height(of: "item:0") == 200, "a wider list still, whose rows are 700 points across")
  }
}

/// The rows of the agent Message `message`, whose Markdown is `markdown`.
private func blockRows(_ markdown: String, of message: String = "m") -> [ConversationRow] {
  agentMessageItems(message: message, markdown: markdown, model: nil).map { .item($0) }
}

@Suite struct BlockMarginsTests {
  private func gaps(_ markdown: String) -> [CGFloat?] {
    let rows = blockRows(markdown)
    return zip(rows, rows.dropFirst()).map { $1.gap(below: $0) }
  }

  @Test func betweenTwoBlocksOfAMessageTheGapIsTheLargerOfTheUppersBottomMarginAndTheLowersTop() {
    #expect(gaps("a\n\nb\n\n# c\n\nd") == [0.8, 1.6, 0.8])
    #expect(gaps("a\n\n```\nb\n```\n\nc") == [0.88, 0.8])
    #expect(gaps("a\n\n| b |\n|---|\n\nc\n\n***\n\nd") == [1.6, 1.6, 1.6, 1.6])
  }

  @Test func aQuotationsMarginsAndAListsComeUpFromWhatTheyHold() {
    #expect(gaps("a\n\n- b\n- c\n\n> d\n\ne") == [0.8, 0.8, 0.8])
    #expect(gaps("a\n\n- b\n\n  ```\n  c\n  ```\n\nd") == [0.88, 0.8])
    #expect(gaps("a\n\n- b\n  > | c |\n  > |---|\n\nd") == [1.6, 1.6], "however deep")
  }

  @Test func blocksOfTwoMessagesAndRowsOfAnythingElseHaveNone() {
    let rows = blockRows("a") + blockRows("b", of: "n") + [.item(ConversationItem(id: "e", kind: .error(text: "e")))]
    #expect(zip(rows, rows.dropFirst()).allSatisfy { $1.gap(below: $0) == nil })
  }
}

@Suite @MainActor struct ConversationBlockTests {
  private func list(_ markdown: String) -> (view: FootCollectionView, follower: ConversationFollower) {
    let (view, follower) = conversationList(rows: 0)
    take(markdown, in: view, follower)
    return (view, follower)
  }

  private func take(_ markdown: String, in view: FootCollectionView, _ follower: ConversationFollower) {
    follower.take(blockRows(markdown))
    for _ in 0..<4 {
      view.layoutIfNeeded()
    }
  }

  /// The heads of the rows as drawn, top first.
  private func drawn(in view: FootCollectionView) throws -> [CGFloat] {
    try (0..<view.numberOfItems(inSection: 0)).map {
      try #require(view.cellForItem(at: IndexPath(item: $0, section: 0))).frame.minY
    }
  }

  @Test func blocksStandByTextualsGapsAtWhateverSizeTheTextIs() throws {
    let (view, follower) = list("a\n\nb\n\n# c")
    defer { withExtendedLifetime(follower) {} }
    let em = UIFont.preferredFont(forTextStyle: .body, compatibleWith: view.traitCollection).pointSize
    let standing = try drawn(in: view)
    #expect(standing[1] - standing[0] - 60 == floor(0.8 * em))
    #expect(standing[2] - standing[1] - 60 == floor(1.6 * em))

    view.traitOverrides.preferredContentSizeCategory = .accessibilityLarge
    view.updateTraitsIfNeeded()
    for _ in 0..<4 {
      view.layoutIfNeeded()
    }
    let larger = UIFont.preferredFont(forTextStyle: .body, compatibleWith: view.traitCollection).pointSize
    #expect(larger > em)
    let grown = try drawn(in: view)
    #expect(grown[1] - grown[0] - 60 == floor(0.8 * larger))
  }

  /// With a row coming at the foot in the same change, as where one piece of a Message does both, and without.
  @Test(arguments: ["", "\n\nand one more"])
  func whatAReaderAwayFromTheFootSeesStaysWhereItStandsAsAGapAboveItChanges(arriving: String) throws {
    let rest = (0..<60).map { "\n\nparagraph \($0)" }.joined()
    let (view, follower) = list("a\n\n| b |" + rest)
    view.setContentOffset(CGPoint(x: 0, y: view.contentOffset.y - 900), animated: false)
    for _ in 0..<4 {
      view.layoutIfNeeded()
    }
    #expect(!follower.following)
    let seen = try #require(view.indexPathsForVisibleItems.max())
    func stands() throws -> CGFloat {
      try #require(view.layoutAttributesForItem(at: seen)).frame.minY - view.contentOffset.y
    }
    let before = (stands: try stands(), offset: view.contentOffset.y)
    let rows = follower.geometry.ids.count
    take("a\n\n| b |\n|---|" + rest + arriving, in: view, follower)
    #expect(follower.geometry.ids.count == rows + (arriving.isEmpty ? 0 : 1))
    #expect(view.contentOffset.y > before.offset, "the table stands further from what is above and below it")
    #expect(try stands() == before.stands)
  }

  @Test func aBlockComingToBeOfAnotherKindStandsByThatKindsGapThoughNothingElseMoved() throws {
    let (view, follower) = list("a\n\n| b |")
    let paragraph = try drawn(in: view)
    take("a\n\n| b |\n|---|", in: view, follower)
    let table = try drawn(in: view)
    let em = UIFont.preferredFont(forTextStyle: .body, compatibleWith: view.traitCollection).pointSize
    #expect(paragraph[1] - paragraph[0] - 60 == floor(0.8 * em))
    #expect(table[1] - table[0] - 60 == floor(1.6 * em))
  }

  @Test func aTailJoiningTheBlockAboveItWithdrawsItsRowAndWhatTakesItsIdNextStandsAsItMeasures() {
    let (view, follower) = list("a\n\n1. b\n\n2")
    #expect(follower.geometry.ids == ["item:m#0", "item:m#1", "item:m#2"])
    follower.report("item:m#2", 200)
    #expect(follower.geometry.height(of: "item:m#2") == 200)

    take("a\n\n1. b\n\n2. c", in: view, follower)
    #expect(follower.geometry.ids == ["item:m#0", "item:m#1"])
    #expect(view.numberOfItems(inSection: 0) == 2)
    follower.report("item:m#2", 300)
    follower.report("item:m#1", 90)
    #expect(follower.geometry.height(of: "item:m#1") == 90, "the block above grew, at once")

    take("a\n\n1. b\n\n2. c\n\nd", in: view, follower)
    #expect(follower.geometry.ids == ["item:m#0", "item:m#1", "item:m#2"])
    #expect(follower.geometry.height(of: "item:m#2") == 60, "measured itself, not as the row that left")
    #expect(follower.geometry.height(of: "item:m#1") == 90, "and the block above stands as it was")
    #expect(follower.following && view.distanceToFoot < 1, "at the foot all the while")
  }
}

@Suite struct FakeBlocksTests {
  /// The fake's answers stand by the core's own cut, each under its Message's id and its place in it, the Model's line
  /// on the first alone.
  @Test func theFakesAnswersAreCutAsTheCoreCutsThem() throws {
    let items = FakeConversation.items(.settled).suffix(5)
    #expect(items.map(\.id) == (0..<5).map { "answer#\($0)" })
    let models = items.map { item -> String? in
      if case .agentBlock(_, _, _, _, let model, _) = item.kind { model } else { "not a block" }
    }
    #expect(models == ["auto · gpt-5.5", nil, nil, nil, nil])
  }

  @Test func aStreamingAnswerGrownByABlockLeavesTheBlocksBeforeAsTheyWere() {
    let before = FakeConversation.agent("answer", FakeLong.streamed(4))
    let after = FakeConversation.agent("answer", FakeLong.streamed(5))
    #expect(Array(after.dropLast()) == before, "what stood stands, and one more comes")
  }
}

@Suite struct ListenedInOrderTests {
  @Test func everyChangeIsKeptInOrder() async {
    let subscription = CountedSubscription()
    let stream: AsyncStream<Int> = listened(everyChange: true) { send in
      for value in 1...3 { send(value) }
      return subscription
    }
    var heard: [Int] = []
    for await value in stream {
      heard.append(value)
      if heard.count == 3 { break }
    }
    #expect(heard == [1, 2, 3])
  }
}

@Suite @MainActor struct SessionStackTests {
  @Test func settlingTheTreesRowOnlyLeavesTheRouteThatAsked() {
    let root = SessionRoute(session: "workstation-key/12")
    let child = root.pushing("workstation-key/12.1")
    let stack = SessionStack(core: FakeWindow(.paired), path: [.session(root), .session(child)])
    stack.settled("workstation-key/1", whileViewing: child)
    #expect(stack.openSession == child)
    let reopened = root.pushing(child.session)
    stack.path = [.session(root), .session(reopened)]
    stack.settled(root.session, whileViewing: child)
    #expect(stack.openSession == reopened)
    stack.settled(root.session, whileViewing: reopened)
    #expect(stack.path.isEmpty)
  }

  @Test func aNoticeIsSaidByOneScreenOfTheWindowAsTheColumnsStandAndByNoneBeneathASheet() {
    let core = FakeWindow(.paired)
    let waiting = SessionRoute(session: "workstation-key/3")
    let stack = SessionStack(core: core, path: [.session(waiting)])
    let says = { (stack.saysNotices(listing: true), stack.saysNotices(listing: false)) }
    // Whichever screen stands in the one column: neither stands beneath the other.
    #expect(says() == (true, true))
    stack.noticeSaid = .listing
    #expect(says() == (true, false), "the listing, over the main view")
    stack.noticeSaid = .mainView
    #expect(says() == (false, true), "the main view, the listing beside it or put away")
    for said in [NoticeSaid.oneColumn, .listing, .mainView] {
      stack.noticeSaid = said
      stack.listingSheet = .servers
      #expect(says() == (false, false), "beneath the listing's sheet, \(said)")
      stack.listingSheet = nil
      stack.model(for: waiting).showingTree = true
      #expect(says() == (false, false), "beneath the tree's sheet, \(said)")
      stack.model(for: waiting).showingTree = false
    }
    // Only the screen on top presents: one beneath it presents nothing, as it is not in the window.
    stack.model(for: waiting).showingTree = true
    stack.push(.work(waiting, turn: "work"))
    #expect(says() == (false, true), "the tree of a Session beneath its Turn's work")
  }

  @Test func aSessionIsClosedInTheCoreOnceItsScreenLeavesThePathAndNotBefore() {
    let core = FakeWindow(.paired)
    let working = SessionRoute(session: "workstation-key/1")
    let settled = SessionRoute(session: "workstation-key/7")
    let stack = SessionStack(core: core)
    stack.path = [.session(working)]
    let model = stack.model(for: working)
    #expect(stack.model(for: working) === model, "opened once for its screen")
    stack.path.append(.session(settled))
    _ = stack.model(for: settled)
    let sessions = core.opened.withLock { $0 }
    #expect(sessions.count == 2)
    #expect(!sessions[0].isClosed && !sessions[1].isClosed, "both still pushed")

    stack.path.removeLast()
    #expect(!sessions[0].isClosed, "still pushed")
    #expect(sessions[1].isClosed, "popped, so closed")
    stack.path = []
    #expect(sessions[0].isClosed, "popped to the listing, so closed")
  }

  @Test func aSessionStaysOpenWhileItsTurnsWorkOrAnActivityIsPushedOverIt() {
    let core = FakeWindow(.paired)
    let settled = SessionRoute(session: "workstation-key/7")
    let stack = SessionStack(core: core)
    stack.path = [.session(settled)]
    let model = stack.model(for: settled)
    stack.path.append(.work(settled, turn: "work"))
    stack.path.append(.detail(settled, activity: "check"))
    #expect(stack.model(for: settled) === model, "the work and the detail read through the Session's own")
    let session = core.opened.withLock { $0[0] }
    stack.path.removeLast(2)
    #expect(!session.isClosed, "its own screen is still pushed")
    stack.path = []
    #expect(session.isClosed)
  }

  @Test func theSameSessionPushedTwiceIsTwoScreens() {
    #expect(SessionRoute(session: "a") != SessionRoute(session: "a"))
  }

  @Test func anEntryChosenInTheTreeIsPushedPoppedBackToOrLeftAsTheOneOpen() {
    let core = FakeWindow(.paired)
    let parent = SessionRoute(session: "workstation-key/12")
    let stack = SessionStack(core: core)
    stack.path = [.session(parent), .work(parent, turn: "work")]
    let explorer = SessionRoute(session: "workstation-key/12.1")
    stack.path.append(.session(explorer))

    // Not on the stack, it is pushed over whatever is open.
    stack.show("workstation-key/12.4", over: explorer)
    #expect(stack.path.count == 4)
    guard case .session(let grepper) = stack.path.last else {
      Issue.record("a Session pushed")
      return
    }
    #expect(grepper.session == "workstation-key/12.4")

    // The one open: nothing more.
    stack.show("workstation-key/12.4", over: grepper)
    #expect(stack.path.count == 4)

    // On the stack, it is popped back to, with what was pushed over it.
    stack.show("workstation-key/12.1", over: grepper)
    #expect(stack.path == [.session(parent), .work(parent, turn: "work"), .session(explorer)])
    stack.show("workstation-key/12", over: explorer)
    #expect(stack.path == [.session(parent)])
  }

  @Test func aSessionChosenInTheListingTakesThePlaceOfWhatIsOpenAndTheOneOpenIsPoppedBackTo() {
    let stack = SessionStack(core: FakeWindow(.paired))
    stack.open("workstation-key/7")
    let first = stack.path
    #expect(first.compactMap(\.route).map(\.session) == ["workstation-key/7"])
    guard case .session(let settled) = first.first else {
      Issue.record("a Session open")
      return
    }
    stack.push(.work(settled, turn: "work"))
    // Tapped twice it is pushed once.
    stack.push(.work(settled, turn: "work"))
    #expect(stack.path.count == 2)
    stack.open("workstation-key/7")
    #expect(stack.path == first, "the same screen, read no more than it was")
    stack.open("workstation-key/1")
    #expect(stack.path.count == 1 && stack.path != first)
    stack.compose()
    guard case .landing = stack.path.first, stack.path.count == 1 else {
      Issue.record("the new-session screen open: \(stack.path)")
      return
    }
  }

  @Test func aSessionGoneIsLeftWithWhatIsPushedOverIt() {
    let stack = SessionStack(core: FakeWindow(.paired))
    let parent = SessionRoute(session: "workstation-key/12")
    let explorer = SessionRoute(session: "workstation-key/12.1")
    stack.path = [
      .session(parent), .work(parent, turn: "work"), .session(explorer), .work(explorer, turn: "work"),
    ]
    stack.leave(explorer)
    #expect(stack.path == [.session(parent), .work(parent, turn: "work")])
    stack.leave(explorer)
    #expect(stack.path.count == 2, "left already")
    stack.leave(parent)
    #expect(stack.path.isEmpty)
  }

  @Test func theScreenAtRestIsNotOpenUntilItIsOpenedAndThenAnotherRests() async throws {
    let core = FakeWindow(.composing)
    let stack = SessionStack(core: core)
    let route = stack.rest
    let resting = stack.landing(for: route)
    #expect(stack.path.isEmpty && stack.kept.isEmpty)
    stack.open("workstation-key/7")
    stack.path = []
    #expect(stack.landing(for: route) === resting, "kept while others come and go")

    // Its first Prompt opens it, and it is that Session's.
    let following = Task { await resting.follow() }
    defer { following.cancel() }
    for _ in 0..<300 where resting.landing == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    resting.text = "Map the workspace"
    resting.send()
    let begun = try #require(resting.begun)
    #expect(stack.path == [.landing(route)])
    #expect(stack.kept == [.session(begun.session)])
    #expect(stack.model(for: begun.route) === begun, "not closed")
    #expect(stack.rest != route)
    // Found gone, the screen is left as any Session's is.
    stack.leave(begun.route)
    #expect(stack.path.isEmpty)
  }
}

/// How many readings of a conversation have begun, and how many of them have ended.
private struct Readings: Equatable {
  var begun = 0
  var ended = 0
}

/// An open Session that counts how its conversation is read, and is `opened` in all else.
private final class CountedSession: OpenedSession {
  private let opened: any OpenedSession
  private let counted = Mutex(Readings())

  init(_ opened: any OpenedSession) {
    self.opened = opened
  }

  var readings: Readings { counted.withLock { $0 } }

  func conversation() -> AsyncStream<ConversationChange> {
    counted.withLock { $0.begun += 1 }
    let changes = opened.conversation()
    return AsyncStream { continuation in
      let reading = Task {
        for await change in changes {
          continuation.yield(change)
        }
        continuation.finish()
      }
      continuation.onTermination = { [weak self] _ in
        reading.cancel()
        self?.counted.withLock { $0.ended += 1 }
      }
    }
  }

  var reference: String { opened.reference }
  func tryAgain() async throws(ActError) { try await opened.tryAgain() }
  func frame() -> AsyncStream<SessionFrame> { opened.frame() }
  func work(_ turn: String?) -> AsyncStream<TurnWork> { opened.work(turn) }
  func detail(_ activity: String) -> AsyncStream<ActivityDetail> { opened.detail(activity) }
  func tree() -> AsyncStream<SubagentTree> { opened.tree() }
  func updateWatches(_ action: WatchAction) async throws(ActError) { try await opened.updateWatches(action) }
  func dismissWatches() { opened.dismissWatches() }
  func stopSubagent(_ session: String) async throws(ActError) { try await opened.stopSubagent(session) }
  func close() { opened.close() }
  func send(_ text: String) async throws(ActError) { try await opened.send(text) }
  func queue(_ text: String) async throws(ActError) { try await opened.queue(text) }
  func steerNow(_ prompt: String) async throws(ActError) { try await opened.steerNow(prompt) }
  func cancelQueued(_ prompt: String) async throws(ActError) { try await opened.cancelQueued(prompt) }
  func lowerPosture() async throws(ActError) { try await opened.lowerPosture() }
  func stop() async throws(ActError) { try await opened.stop() }
  func decide(_ approval: String, _ decision: DecisionKind) async throws(ActError) {
    try await opened.decide(approval, decision)
  }
  func answer(_ questionnaire: String, _ answers: [GivenAnswer]) async throws(ActError) {
    try await opened.answer(questionnaire, answers)
  }
  func decline(_ questionnaire: String) async throws(ActError) { try await opened.decline(questionnaire) }
  func dismiss() { opened.dismiss() }
  func review() { opened.review() }
  func messageMarkdown(_ message: String) -> String? { opened.messageMarkdown(message) }
  func visualSummary(_ visualID: String) async throws(VisualFetchError) -> VisualSummary {
    try await opened.visualSummary(visualID)
  }
  func visualStill(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
    try await opened.visualStill(visualID)
  }
  func visualDocumentBundle(_ visualID: String) async throws(VisualFetchError) -> VisualDocumentBundle {
    try await opened.visualDocumentBundle(visualID)
  }

  func visualExport(_ visualID: String) async throws(VisualFetchError) -> VisualPayload {
    try await opened.visualExport(visualID)
  }
}

@Suite @MainActor struct AsideTests {
  private let settled = SessionRoute(session: "workstation-key/7")
  private let other = SessionRoute(session: "workstation-key/1")

  /// A stack with the settled Session open and read, whose Turns are "earlier-work" and, the latest, "work".
  private func read() async throws -> SessionStack {
    let stack = SessionStack(core: FakeWindow(.paired), path: [.session(settled)])
    let model = stack.model(for: settled)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    for _ in 0..<300 where model.conversation.latestTurn == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.conversation.latestTurn == "work")
    return stack
  }

  @Test func itBeginsHiddenAtWorkOrShownAtTheKindGiven() {
    let aside = Aside()
    #expect(!aside.shown && aside.kind == .work)
    let tree = Aside(showing: .tree)
    #expect(tree.shown && tree.kind == .tree)
    #expect(Aside(showing: .work).shown)
  }

  @Test func whereItHasRoomACardShowsItAtThatTurnAndPushesNothing() async throws {
    let stack = try await read()
    stack.aside.hasRoom = true
    stack.lead(to: .work(settled, turn: "earlier-work"))
    #expect(stack.aside.shown && stack.aside.kind == .work)
    #expect(stack.aside.place(of: settled) == Aside.Place(held: "earlier-work"))
    // The latest Turn's is the one it would be at unasked.
    stack.lead(to: .work(settled, turn: "work"))
    #expect(stack.aside.place(of: settled) == Aside.Place())
    #expect(stack.path == [.session(settled)])
  }

  @Test func whereItHasNoRoomWhatARowLeadsToIsPushedAndTheTreeIsNotItsToShow() async throws {
    let stack = try await read()
    stack.lead(to: .work(settled, turn: "work"))
    #expect(stack.path == [.session(settled), .work(settled, turn: "work")])
    #expect(!stack.showTree())
    stack.path.removeLast()
    stack.lead(to: .detail(settled, activity: "compaction"))
    #expect(stack.path == [.session(settled), .detail(settled, activity: "compaction")])
    #expect(!stack.aside.shown && stack.aside.kind == .work)
    #expect(stack.aside.place(of: settled) == Aside.Place())
  }

  @Test func theTreeShownAgainChangesNothingAndACardTurnsItBackToWork() async throws {
    let stack = try await read()
    stack.aside.hasRoom = true
    for _ in 0..<2 {
      #expect(stack.showTree())
      #expect(stack.aside.shown && stack.aside.kind == .tree)
    }
    stack.lead(to: .work(settled, turn: "work"))
    #expect(stack.aside.shown && stack.aside.kind == .work)
  }

  @Test func anActivityPushedInItHoldsItAtThatTurnUntilItIsPopped() {
    let aside = Aside()
    let check = Pushed.detail(settled, activity: "check")
    aside.push([check], latest: "work", in: settled)
    #expect(aside.place(of: settled) == Aside.Place(held: "work", pushed: [check]))
    // Popped with that Turn still the latest, it follows again; with another begun meanwhile, it stays.
    aside.push([], latest: "work", in: settled)
    #expect(aside.place(of: settled) == Aside.Place())
    aside.push([check], latest: "work", in: settled)
    aside.push([], latest: "next", in: settled)
    #expect(aside.place(of: settled) == Aside.Place(held: "work"))
    // And over an earlier Turn's work, that Turn's.
    aside.holdWork(of: "earlier-work", latest: "next", in: settled)
    aside.push([check], latest: "next", in: settled)
    aside.push([], latest: "next", in: settled)
    #expect(aside.place(of: settled) == Aside.Place(held: "earlier-work"))
  }

  @Test func theChooserTurnsWhatItHoldsAndNothingOfWhereItStands() {
    let aside = Aside()
    let check = Pushed.detail(settled, activity: "check")
    // Held at an earlier Turn, and at an Activity's whole, the latest is followed again.
    aside.holdWork(of: "earlier-work", latest: "work", in: settled)
    aside.push([check], latest: "work", in: settled)
    aside.holdTree()
    #expect(aside.kind == .tree)
    aside.holdLatest("work", in: settled)
    #expect(aside.kind == .work && aside.place(of: settled) == Aside.Place())
    // Nor is it held at a Turn where there is none yet.
    aside.holdTree()
    aside.holdLatest(nil, in: settled)
    #expect(aside.kind == .work && aside.place(of: settled) == Aside.Place())
    #expect(!aside.shown && !aside.hasRoom && !aside.standsBeside)
  }

  @Test func theTurnWhoseWorkItIsOnScreenAtIsTheOnlyOneMarked() async throws {
    let stack = try await read()
    let model = stack.model(for: settled)
    stack.aside.hasRoom = true
    stack.lead(to: .work(settled, turn: "work"))
    #expect(stack.turnInAside(of: model) == nil, "not on screen")
    stack.aside.standsBeside = true
    #expect(stack.turnInAside(of: model) == "work")
    stack.lead(to: .work(settled, turn: "earlier-work"))
    #expect(stack.turnInAside(of: model) == "earlier-work")
    stack.lead(to: .detail(settled, activity: "compaction"))
    #expect(stack.turnInAside(of: model) == "earlier-work", "pushed over its work")
    // The kind the tree's, its Session has none, so its work shows.
    #expect(stack.showTree() && model.frame?.tree == nil)
    #expect(stack.turnInAside(of: model) == "earlier-work")
    // Another Session on top is the one it answers for.
    stack.path.append(.session(other))
    #expect(stack.turnInAside(of: model) == nil)
    stack.path.removeLast()
    stack.aside.standsBeside = false
    #expect(stack.turnInAside(of: model) == nil)
  }

  @Test func noTurnIsMarkedWhileTheTreeShows() async throws {
    let delegating = SessionRoute(session: "workstation-key/12")
    let stack = SessionStack(core: FakeWindow(.paired), path: [.session(delegating)])
    let model = stack.model(for: delegating)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    for _ in 0..<300 where model.conversation.latestTurn == nil || model.frame?.tree == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.frame?.tree?.title == "Subagents")
    stack.aside.standsBeside = true
    #expect(stack.turnInAside(of: model) == "work")
    stack.aside.holdTree()
    #expect(stack.asideShowsTree(of: model) && stack.turnInAside(of: model) == nil)
  }

  @Test func theTurnItIsAtAskedForAgainReturnsToTheTopOfItsWork() {
    let aside = Aside()
    aside.holdWork(of: "earlier-work", latest: "work", in: settled)
    #expect(aside.returns == 0, "another Turn's begins at its top")
    aside.holdWork(of: "earlier-work", latest: "work", in: settled)
    #expect(aside.returns == 1)
    aside.holdLatest("work", in: settled)
    #expect(aside.returns == 1)
    aside.holdWork(of: "work", latest: "work", in: settled)
    #expect(aside.returns == 2)
    aside.push([.detail(settled, activity: "check")], latest: "work", in: settled)
    aside.holdWork(of: "work", latest: "work", in: settled)
    #expect(aside.returns == 3 && aside.place(of: settled) == Aside.Place())
  }

  @Test func theConversationIsReadOnceForAllThatFollowItAndUntilTheLastGoes() async throws {
    let core = FakeWindow(.paired)
    let opened = CountedSession(core.openSession("workstation-key/7"))
    let model = SessionModel(core: core, route: SessionRoute(session: opened.reference), opened: opened)
    let screen = Task { await model.followConversation() }
    let aside = Task { await model.followConversation() }
    for _ in 0..<300 where model.conversation.latestTurn == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.conversation.latestTurn == "work")
    #expect(opened.readings == Readings(begun: 1, ended: 0))
    // One goes, and it is read on for the other.
    screen.cancel()
    await screen.value
    model.text = "Go on"
    await model.send()
    for _ in 0..<300 where model.conversation.latestTurn == "work" {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.conversation.latestTurn == "turn-sent-1")
    #expect(opened.readings == Readings(begun: 1, ended: 0))
    // The last goes, and it is read no more, until another comes.
    aside.cancel()
    await aside.value
    for _ in 0..<300 where opened.readings.ended == 0 {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(opened.readings == Readings(begun: 1, ended: 1))
    await model.stop()
    model.text = "And again"
    await model.send()
    try await Task.sleep(for: .milliseconds(100))
    #expect(model.conversation.latestTurn == "turn-sent-1")
    let again = Task { await model.followConversation() }
    defer { again.cancel() }
    for _ in 0..<300 where model.conversation.latestTurn == "turn-sent-1" {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.conversation.latestTurn == "turn-sent-2")
    #expect(opened.readings == Readings(begun: 2, ended: 1))
  }

  @Test func withNoTurnItsWorkIsTheCoresLineUntilTheFirstBegins() async throws {
    // Not read, read with no Turn, and the first begun.
    let opened = FakeWindow(.paired).openSession("workstation-key/11")
    var work = opened.work(nil).makeAsyncIterator()
    #expect(await work.next() == TurnWork(title: "", items: [], empty: "Loading"))
    #expect(await work.next() == TurnWork(title: "", items: [], empty: "Nothing done yet"))
    try await opened.stop()
    let sending = Task { try await opened.send("Go on") }
    while let next = await work.next() {
      if next.title == "Working" { break }
      #expect(next.empty == "Nothing done yet")
    }
    try await sending.value
    // One that cannot be read says why.
    let behind = FakeWindow(.releases).openSession("laptop-key/4")
    var said = behind.work(nil).makeAsyncIterator()
    #expect(await said.next()?.empty?.hasPrefix("This session cannot be read yet") == true)
  }

  @Test func theSceneKeepsNothingOfIt() async throws {
    let stack = try await read()
    let kept = stack.kept
    stack.aside.hasRoom = true
    stack.lead(to: .work(settled, turn: "earlier-work"))
    stack.lead(to: .detail(settled, activity: "compaction"))
    #expect(stack.showTree())
    #expect(stack.kept == kept)
    let restored = SessionStack(core: FakeWindow(.paired), restoring: kept)
    #expect(!restored.aside.shown && restored.aside.kind == .work)
  }

  @Test func whatItHoldsChangesWhileItIsOffScreenAndIsKeptFromOneSessionToTheNext() async throws {
    let stack = try await read()
    stack.aside.hasRoom = true
    #expect(stack.showTree())
    stack.aside.shown = false
    stack.aside.hasRoom = false
    #expect(stack.aside.kind == .tree)
    stack.open("workstation-key/1")
    #expect(stack.aside.kind == .tree)
    stack.compose()
    stack.path = []
    #expect(stack.aside.kind == .tree && !stack.aside.shown)
  }

  @Test func satLikeALaptopACardAndTheTreeButtonTurnItAndNeitherPushNorPresentNorHaveItShown() async throws {
    let stack = try await read()
    for shown in [false, true] {
      stack.aside.shown = shown
      for keyboard: CGFloat in [0, 495] {
        stack.pose.fold = Fold(top: 455.5, bottom: 495.5, window: 951)
        stack.pose.take(WindowFoot(safeArea: max(34, keyboard), keyboard: keyboard))
        stack.lead(to: .work(settled, turn: "earlier-work"))
        #expect(stack.aside.kind == .work && stack.aside.place(of: settled) == Aside.Place(held: "earlier-work"))
        stack.lead(to: .detail(settled, activity: "compaction"))
        #expect(stack.aside.place(of: settled).pushed == [.detail(settled, activity: "compaction")])
        #expect(stack.showTree() && stack.aside.kind == .tree)
        stack.lead(to: .work(settled, turn: "work"))
        #expect(stack.aside.kind == .work && stack.aside.place(of: settled) == Aside.Place())
        #expect(stack.path == [.session(settled)])
        #expect(stack.aside.shown == shown)
      }
      // Laid flat, with no room beside the main view, they are as they were.
      stack.pose.fold = nil
      stack.pose.take(WindowFoot(safeArea: 34, keyboard: 0))
      #expect(!stack.showTree())
      stack.lead(to: .work(settled, turn: "work"))
      #expect(stack.path == [.session(settled), .work(settled, turn: "work")])
      stack.path = [.session(settled)]
    }
  }

  @Test func satLikeALaptopItIsOnScreenBelowAnySessionOnTopWhileNoKeyboardIsUp() async throws {
    let stack = try await read()
    let model = stack.model(for: settled)
    #expect(!stack.asideIsOnScreen)
    stack.pose.fold = Fold(top: 455.5, bottom: 495.5, window: 951)
    #expect(stack.asideIsOnScreen && stack.asideStandsBelow && !stack.aside.standsBeside && !stack.aside.shown)
    #expect(stack.turnInAside(of: model) == "work")
    stack.pose.take(WindowFoot(safeArea: 34, keyboard: 0))
    #expect(stack.asideIsOnScreen)
    stack.pose.take(WindowFoot(safeArea: 495.3, keyboard: 495.3))
    #expect(!stack.asideIsOnScreen)
    #expect(stack.turnInAside(of: model) == nil)
    stack.pose.take(WindowFoot(safeArea: 34, keyboard: 0))
    stack.path.append(.session(other))
    #expect(stack.asideStandsBelow && stack.turnInAside(of: model) == nil)
    stack.path = [.session(settled)]
    #expect(stack.turnInAside(of: model) == "work")
    // Under a Turn's work or an Activity's whole pushed over it too.
    stack.path = [.session(settled), .work(settled, turn: "work"), .detail(settled, activity: "compaction")]
    #expect(stack.asideStandsBelow && stack.turnInAside(of: model) == "work")
    stack.compose()
    #expect(!stack.asideStandsBelow, "no Session open")
    stack.path = [.session(settled)]
    stack.pose.fold = nil
    #expect(!stack.asideIsOnScreen)
  }

  @Test func aCompactionsWholeIsPushedOverTheWorkItIsAt() async throws {
    let stack = try await read()
    stack.aside.hasRoom = true
    _ = stack.showTree()
    stack.lead(to: .detail(settled, activity: "compaction"))
    #expect(stack.aside.shown && stack.aside.kind == .work)
    #expect(stack.aside.place(of: settled).pushed == [.detail(settled, activity: "compaction")])
    #expect(stack.path == [.session(settled)])
  }

  @Test func itAnswersForTheSessionOnTopAndForgetsOneThatHasGone() {
    let stack = SessionStack(core: FakeWindow(.paired))
    #expect(stack.openSession == nil)
    stack.compose()
    #expect(stack.openSession == nil, "none open")
    stack.path = [.session(settled)]
    #expect(stack.openSession == settled)
    stack.path.append(.work(settled, turn: "work"))
    #expect(stack.openSession == settled, "its Turn's work pushed over it")
    stack.aside.holdWork(of: "earlier-work", latest: "work", in: settled)
    stack.path = [.session(settled), .session(other)]
    #expect(stack.openSession == other)
    #expect(stack.aside.place(of: other) == Aside.Place())
    #expect(stack.aside.place(of: settled) == Aside.Place(held: "earlier-work"))
    stack.path = [.session(other)]
    #expect(stack.aside.place(of: settled) == Aside.Place(), "gone")
  }

  @Test func eachSessionOnThePathKeepsItsOwnPlaceAndBackFindsItsParentsAsItWasLeft() async throws {
    let stack = try await read()
    stack.aside.hasRoom = true
    stack.lead(to: .work(settled, turn: "earlier-work"))
    stack.lead(to: .detail(settled, activity: "compaction"))
    let left = Aside.Place(held: "earlier-work", pushed: [.detail(settled, activity: "compaction")])
    #expect(stack.aside.place(of: settled) == left)
    // A Subagent's Session pushed over it begins at its own latest Turn, and keeps a place of its own.
    let subagent = SessionRoute(session: "workstation-key/12.1")
    stack.path.append(.session(subagent))
    #expect(stack.openSession == subagent)
    #expect(stack.aside.place(of: subagent) == Aside.Place())
    stack.aside.holdDetail("read-store", latest: "work", in: subagent)
    #expect(stack.aside.place(of: settled) == left)
    // Back.
    stack.path.removeLast()
    #expect(stack.openSession == settled)
    #expect(stack.aside.place(of: settled) == left)
    #expect(stack.aside.kind == .work)
    #expect(stack.aside.place(of: subagent) == Aside.Place(), "gone with its screen")
    // Pushed again, it is another screen of it, and begins afresh.
    stack.show("workstation-key/12.1", over: settled)
    #expect(stack.openSession != subagent)
    #expect(stack.aside.place(of: stack.openSession!) == Aside.Place())
  }

  @Test func aSessionOpenedAgainFromTheSidebarOrTheTreeStartsAfreshAtItsLatestTurn() async throws {
    let stack = try await read()
    stack.aside.hasRoom = true
    let subagent = SessionRoute(session: "workstation-key/12.1")
    for opened in [{ stack.open("workstation-key/7") }, { stack.show("workstation-key/7", over: subagent) }] {
      stack.lead(to: .work(settled, turn: "earlier-work"))
      stack.lead(to: .detail(settled, activity: "compaction"))
      _ = stack.showTree()
      stack.path.append(.session(subagent))
      opened()
      #expect(stack.path == [.session(settled)], "the same screen")
      #expect(stack.aside.place(of: settled) == Aside.Place())
      #expect(stack.aside.kind == .tree, "the kind as it stood")
    }
  }

  @Test func aSessionBegunInTheNewSessionScreenIsTheOneOpenAsTheColumnsAreTold() async throws {
    let stack = SessionStack(core: FakeWindow(.composing))
    stack.compose()
    guard case .landing(let route) = stack.path.first else {
      Issue.record("the new-session screen open")
      return
    }
    let landing = stack.landing(for: route)
    let following = Task { await landing.follow() }
    defer { following.cancel() }
    for _ in 0..<300 where landing.landing == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    var told: [SessionRoute?] = []
    stack.moved = { told.append(stack.openSession) }
    landing.text = "Map the workspace"
    landing.send()
    let begun = try #require(landing.begun)
    #expect(told == [begun.route])
    #expect(stack.model(for: begun.route) === begun)
  }
}

@Suite @MainActor struct PoseTests {
  private let across = (frame: CGRect(x: 0, y: 455.5, width: 669, height: 40), isActive: true)

  private let portrait = CGSize(width: 669, height: 951)
  private let landscape = CGSize(width: 951, height: 669)

  @Test func theFoldIsTheActiveRegionWiderThanItIsTallAcrossTheWindow() throws {
    let fold = try #require(Fold(among: [across], in: portrait))
    #expect(fold == Fold(top: 455.5, bottom: 495.5, window: 951))
    #expect(fold.band == 40 && fold.below == 495.5)
    #expect(Fold(among: [], in: portrait) == nil)
    #expect(Fold(among: [(across.frame, false)], in: portrait) == nil, "open flat")
    let book = (frame: CGRect(x: 455.5, y: 0, width: 40, height: 669), isActive: true)
    #expect(Fold(among: [book], in: landscape) == nil, "partly folded like a book")
    #expect(Fold(among: [book, (across.frame, false), across], in: portrait) == fold)
    // Turned while partly folded, the region of the window as it stood lies across no more than that.
    #expect(Fold(among: [across], in: landscape) == nil, "the old region in the turned window")
    #expect(Fold(among: [book], in: portrait) == nil)
  }

  @Test func partlyFoldedLikeABookTheFoldIsTheActiveRegionTallerThanItIsWideFromHeadToFoot() throws {
    let book = (frame: CGRect(x: 455.5, y: 0, width: 40, height: 669), isActive: true)
    let fold = try #require(BookFold(among: [book], in: landscape))
    #expect(fold == BookFold(leading: 455.5, window: 951))
    #expect(fold.after == 495.5)
    #expect(BookFold(among: [], in: landscape) == nil)
    #expect(BookFold(among: [(book.frame, false)], in: landscape) == nil, "open flat")
    #expect(BookFold(among: [across], in: portrait) == nil, "sat like a laptop")
    #expect(BookFold(among: [across, (book.frame, false), book], in: landscape) == fold)
    // Turned while partly folded, the region of the window as it stood stands from head to foot of no more than that.
    #expect(BookFold(among: [book], in: portrait) == nil, "the old region in the turned window")
  }

  @Test func aFoldOfTheWindowAsItWasTallGoesAsItTurns() {
    let pose = Pose()
    let fold = Fold(top: 455.5, bottom: 495.5, window: 951)
    pose.fold = fold
    pose.turns(to: portrait)
    #expect(pose.fold == fold, "the same height")
    pose.turns(to: landscape)
    #expect(pose.fold == nil)
    // A change of size announced and taken back, the fold read again unchanged, which tells nobody, is there again.
    pose.turns(to: portrait)
    #expect(pose.fold == fold)
    pose.turns(to: landscape)
    pose.fold = nil
    pose.turns(to: portrait)
    #expect(pose.fold == nil, "read as gone meanwhile")
    pose.fold = fold
    #expect(pose.fold == fold)
  }

  @Test func aKeyboardTakesTheHalfBelowTheFold() {
    let pose = Pose()
    let fold = Fold(top: 455.5, bottom: 495.5, window: 951)
    #expect(pose.foldWithHalf == nil)
    pose.fold = fold
    #expect(!pose.keyboardIsUp && pose.foldWithHalf == fold)
    let stands = { (safeArea: CGFloat, keyboard: CGFloat) in
      pose.take(WindowFoot(safeArea: safeArea, keyboard: keyboard))
      #expect(pose.keyboard == keyboard)
    }
    // Up where the window's bottom safe area is more than the window's own, rising or dragged down.
    stands(34, 0)
    #expect(!pose.keyboardIsUp && pose.foldWithHalf == fold)
    for (safeArea, keyboard) in [(350, 350), (495.3, 495.3), (34.5, 34.5)] as [(CGFloat, CGFloat)] {
      stands(safeArea, keyboard)
      #expect(pose.keyboardIsUp && pose.foldWithHalf == nil && pose.aboveKeyboard == 0)
    }
    stands(34, 20)
    #expect(!pose.keyboardIsUp && pose.foldWithHalf == fold && pose.aboveKeyboard == 0)
    // And where the band kept for the fold is counted the container's, as the whole of that area's or as the rest of it.
    stands(495.3, 455.3)
    #expect(pose.keyboardIsUp && abs(pose.aboveKeyboard - 40) < 0.01)
    stands(34, 0)
    #expect(!pose.keyboardIsUp && pose.foldWithHalf == fold && pose.aboveKeyboard == 0)
  }
}

@Suite @MainActor struct SidekickTreeTests {
  private let sidekick = SessionRoute(session: "workstation-key/20")

  @Test func aSidekicksSessionPresentsTheUniformSubagentsTreeOfItsOwnSubagents() async throws {
    let stack = SessionStack(core: FakeWindow(.sidekick), path: [.session(sidekick)])
    let model = stack.model(for: sidekick)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    for _ in 0..<300 where model.frame?.tree == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.frame?.tree?.title == "Subagents")
    var trees = model.tree().makeAsyncIterator()
    let tree = try #require(await trees.next())
    #expect(tree.title == "Subagents")
    #expect(tree.rows.map(\.title) == ["Plan the week", "Lay out the week's work", "Find what each machine is doing"])
    #expect(tree.rows.dropFirst().allSatisfy { $0.depth == 1 && $0.session != nil })
    #expect(!tree.rows.contains { $0.title == "Write the parser" }, "a Session it acted on heads its own tree")
  }

  @Test func aSessionASidekickActedOnIsListedAsARowOfItsOwn() async throws {
    let core = FakeWindow(.sidekick)
    var listings = core.listing().makeAsyncIterator()
    let listing = try #require(await listings.next())
    #expect(listing.active.contains { $0.title == "Plan the week" })
    #expect(listing.active.contains { $0.title == "Write the parser" })
  }

  @Test func theTopLevelSessionChosenFromASessionOnAnotherServerOpenedOverItIsPoppedBackTo() {
    let stack = SessionStack(core: FakeWindow(.sidekick))
    let parser = SessionRoute(session: "laptop-key/22")
    stack.path = [.session(sidekick), .session(parser)]
    // Each Session is known by its own Server's key, so one of the laptop's names no Session of the workstation's.
    stack.show("workstation-key/22", over: parser)
    #expect(stack.path.count == 3, "a Session of the same identity on another Server is another Session")
    stack.show("workstation-key/20", over: parser)
    #expect(stack.path == [.session(sidekick)])
  }

  @Test func anEntryOnAnotherServerChosenInTheTreeIsPushedAsItsOwnSession() {
    let stack = SessionStack(core: FakeWindow(.sidekick))
    stack.path = [.session(sidekick)]
    stack.show("laptop-key/22", over: sidekick)
    guard case .session(let pushed) = stack.path.last else {
      Issue.record("a Session pushed")
      return
    }
    #expect(pushed.session == "laptop-key/22")
    #expect(stack.path.count == 2)
  }
}

@Suite @MainActor struct RemoteSubagentTests {
  private let parent = SessionRoute(session: "workstation-key/12")

  @Test func aSessionPushedFromInsideATreeIsOpenedInsideTheTreeOfTheFirstSessionOfItPushed() {
    let stack = SessionStack(core: FakeWindow(.several))
    stack.path = [.session(parent)]
    stack.show("homelab-key/12.7", over: parent)
    guard case .session(let parser) = stack.path.last else {
      Issue.record("a Session pushed")
      return
    }
    #expect(parser.session == "homelab-key/12.7")
    #expect(parser.within == parent.session)
    // One pushed over that, on the home lab too, is of the same tree, which the workstation heads.
    stack.show("homelab-key/12.8", over: parser)
    guard case .session(let beneath) = stack.path.last else {
      Issue.record("a Session pushed")
      return
    }
    #expect(beneath.within == parent.session)
    // The bar's "Review" pushes inside the tree too.
    stack.path = [.session(parent)]
    #expect(!stack.review(.session(session: "homelab-key/12.7"), over: parent))
    #expect(stack.path.last?.route?.within == parent.session)
  }

  @Test func aSessionOpenedFromTheListingIsInsideNoTree() {
    let stack = SessionStack(core: FakeWindow(.several))
    stack.open("workstation-key/12")
    #expect(stack.path.first?.route?.within == nil)
  }

  @Test func theSceneKeepsWhichTreeASessionWasPushedFromInsideAndOpensItThereAgain() {
    let core = FakeWindow(.several)
    let stack = SessionStack(core: core)
    stack.path = [.session(parent)]
    stack.show("homelab-key/12.7", over: parent)
    #expect(
      stack.kept == [.session("workstation-key/12"), .subagent("homelab-key/12.7", within: "workstation-key/12")])
    let kept = KeptScene(pushed: stack.kept)
    #expect(KeptScene(stored: kept.stored) == kept)
    let restored = SessionStack(core: core, restoring: kept.pushed)
    #expect(restored.path.last?.route?.session == "homelab-key/12.7")
    #expect(restored.path.last?.route?.within == "workstation-key/12")
  }

  @Test func theLandingStaysWhereItStandsWhereverASessionOpenedLives() {
    let core = FakeWindow(.several)
    _ = core.openSession("workstation-key/12")
    #expect(core.currentRemote() == "workstation")
    _ = core.openSession("homelab-key/2", within: "workstation-key/12")
    #expect(core.currentRemote() == "workstation", "opened inside the workstation's tree")
    _ = core.openSession("homelab-key/2")
    #expect(core.currentRemote() == "workstation", "opened apart from any tree")
  }

  @Test func aSessionOnAnotherServerStepsBackAsItsServersPairingEndsAndTheWindowSaysWhy() async throws {
    let core = FakeWindow(.several)
    let stack = SessionStack(core: core)
    stack.path = [.session(parent)]
    stack.show("homelab-key/2", over: parent)
    guard let pushed = stack.path.last?.route else {
      Issue.record("a Session pushed")
      return
    }
    let model = stack.model(for: pushed)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    var notices = core.notices().makeAsyncIterator()
    #expect(await notices.next() == .some(nil))
    var servers = core.device.servers().makeAsyncIterator()
    let homelab = try #require(await servers.next()?.remotes.first { $0.name == "homelab" })
    try await core.device.removeRemote(homelab.remote)
    for _ in 0..<300 where !model.popped {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.popped, "back to the Session it was pushed over")
    #expect(await notices.next()??.words == "This phone is no longer paired with homelab, where that subagent works")
  }
}

@Suite @MainActor struct TreeAcrossServersTests {
  /// The sheet of `model`'s tree once it has been read.
  private func read(_ model: SessionModel) async throws -> SubagentTree {
    for await tree in model.tree() where !tree.rows.isEmpty {
      return tree
    }
    throw CancellationError()
  }

  @Test func aTreeSpanningServersNamesWhereEachEntryWorksAndOpensOnlyWhatThePhoneReaches() async throws {
    let model = SessionModel(core: FakeWindow(.remoteSubagents), session: "workstation-key/12")
    let tree = try await read(model)
    let row = { (title: String) in tree.rows.first { $0.title == title } }
    #expect(row("Find what holds the session lock")?.place?.workspace == "shaman", "the tree spans places")
    #expect(row("Find what held the lock")?.place == nil, "where its spawner works")
    let parser = try #require(row("Write the parser"))
    #expect(parser.place?.remote == "homelab")
    #expect(parser.place?.workspace == "parser")
    #expect(parser.session == "homelab-key/12.7", "opened on the home lab")
    #expect(parser.stop == "Stop", "and stopped there")
    let lights = try #require(row("Dim the lights"))
    #expect(lights.session == nil)
    #expect(lights.note == "This phone is not paired with attic")
    #expect(lights.place?.remote == "attic")
    #expect(lights.stop == nil)
    let indexer = try #require(row("Index the logs"))
    #expect(indexer.dimmed && indexer.session == nil && indexer.stop == nil)
    #expect(indexer.line == "Indexer · not answering")
    #expect(row("Map the lock's callers")?.note == "Update workstation to open this here")
    #expect(tree.count == "10 · 5 working, 1 monitoring")
    #expect(lights.trailing == "Needs approval", "what waits there is said, though nothing of it is acted on here")
  }

  @Test func aReviewOfOneWaitingOnAServerThePhoneIsNotPairedWithOpensTheTree() async throws {
    let core = FakeWindow(.remoteSubagents)
    let parent = SessionRoute(session: "workstation-key/12")
    let stack = SessionStack(core: core)
    stack.path = [.session(parent)]
    let model = stack.model(for: parent)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    for _ in 0..<500 where model.frame?.bar?.review == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    let bar = try #require(model.frame?.bar)
    #expect(bar.words == "Lights needs approval")
    let review = try #require(bar.review)
    #expect(review.opens == .tree, "the phone opens nothing in the attic")
    #expect(stack.review(review.opens, over: parent), "the tree is opened")
    #expect(stack.path == [.session(parent)], "and nothing pushed")
  }

  @Test func aSubagentOnAnotherServerIsStoppedFromItsSwipe() async throws {
    let model = SessionModel(core: FakeWindow(.remoteSubagents), session: "workstation-key/12")
    _ = try await read(model)
    await model.stopSubagent("homelab-key/12.7")
    #expect(model.banner == nil)
    let tree = try await read(model)
    let parser = try #require(tree.rows.first { $0.title == "Write the parser" })
    #expect(parser.stop == nil)
    #expect(parser.marker == .stopped)
  }

  @Test func aSubagentOnAnotherServerNamesWhereItWorksAndWhatWaitsQueuedBehindItsWork() async throws {
    let model = SessionModel(
      core: FakeWindow(.remoteSubagents),
      route: SessionRoute(session: "homelab-key/12.7", within: "workstation-key/12"))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    for _ in 0..<300 where model.frame == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    let frame = try #require(model.frame)
    #expect(frame.place == "Parser · haiku · homelab · parser")
    #expect(frame.bar?.words == "Working · 1 queued")
    #expect(frame.bar?.stop == "Stop")
    #expect(frame.composer == nil, "a Subagent takes no Prompt")
  }

  @Test func aSubagentOpenedDirectlyOnItsServerSaysWhoseItIsAndInsideItsParentsTreeDoesNot() async throws {
    /// The header's place of `route`, once its frame is read.
    func place(_ route: SessionRoute) async throws -> String {
      let model = SessionModel(core: FakeWindow(.remoteSubagents), route: route)
      let following = Task { await model.follow() }
      defer { following.cancel() }
      for _ in 0..<300 where model.frame == nil {
        try await Task.sleep(for: .milliseconds(10))
      }
      return try #require(model.frame).place
    }
    // On the home lab, apart from the workstation's tree, Parser is the workstation's, as the home lab names it.
    #expect(
      try await place(SessionRoute(session: "homelab-key/12.7"))
        == "Parser · haiku · homelab · parser · from workstation")
    // Pushed from inside the workstation's tree, it is that tree's, and whose it is goes unsaid.
    #expect(
      try await place(SessionRoute(session: "homelab-key/12.7", within: "workstation-key/12"))
        == "Parser · haiku · homelab · parser")
  }

  @Test func aDelegationsRowNamesWhereItsSubagentWasSpawnedOrWhyThePhoneCannotOpenIt() async throws {
    let model = SessionModel(core: FakeWindow(.remoteSubagents), session: "workstation-key/12")
    var works = model.work("work").makeAsyncIterator()
    let work = try #require(await works.next())
    let rows = work.items.compactMap { item -> WorkRow? in
      if case .row(let row) = item.kind { row } else { nil }
    }
    let parser = try #require(rows.first { $0.title == "Parser" })
    #expect(parser.line == "homelab · parser · Write the parser")
    #expect(parser.tap == .session(session: "homelab-key/12.7"))
    let lights = try #require(rows.first { $0.title == "Lights" })
    #expect(lights.line == "This phone is not paired with attic")
    #expect(lights.trailing == "attic")
    guard case .detail(let activity) = lights.tap else {
      Issue.record("its detail pushed")
      return
    }
    var details = model.detail(activity).makeAsyncIterator()
    let detail = try #require(await details.next())
    #expect(detail.facts.prefix(3).map(\.label) == ["Name", "On", "Workspace"])
    #expect(detail.sections.first?.heading == "Description")
  }
}

@Suite @MainActor struct ReviewTests {
  @Test func aBarsReviewPushesTheOneSubagentWaitingOpensTheTreeOrPresentsTheSessionsOwn() {
    let core = FakeWindow(.subagentsWait)
    let parent = SessionRoute(session: "workstation-key/12")
    let stack = SessionStack(core: core)
    stack.path = [.session(parent)]

    // One Subagent waiting: its Session is pushed over the one whose bar it was.
    #expect(!stack.review(.session(session: "workstation-key/12.4"), over: parent), "no tree")
    guard case .session(let grepper) = stack.path.last else {
      Issue.record("a Session pushed")
      return
    }
    #expect(grepper.session == "workstation-key/12.4")
    #expect(stack.path.count == 2)

    // Several: the tree is opened, and nothing pushed.
    #expect(stack.review(.tree, over: grepper))
    #expect(stack.path.count == 2)

    // Its own, presented again by the core where it stands.
    #expect(!stack.review(.interventions, over: grepper))
    #expect(stack.path == [.session(parent), .session(grepper)])
  }
}

@Suite @MainActor struct SessionModelTests {
  private let working = "workstation-key/1"

  @Test func aStopTheServerRefusesStandsInTheBannerInItsWordsAndStopsNothing() async {
    let core = FakeWindow(.paired)
    let model = SessionModel(core: core, session: "workstation-key/12")
    // A settled Subagent: its Server has nothing to stop.
    await model.stopSubagent("workstation-key/12.2")
    #expect(model.banner == "That subagent is not working")
    #expect(!model.popped)
    var tree = model.tree().makeAsyncIterator()
    #expect(await tree.next()?.loading == "Loading", "the tree is read a while after its first session opens")
  }

  @Test func theComposerOpensOnItsDraftAndHandsTheCoreEachChange() {
    let core = FakeWindow(.paired)
    core.setDraft("half a thought", version: 0, for: working)
    let model = SessionModel(core: core, session: working)
    #expect(model.text == "half a thought")
    model.text = "half a thought, finished"
    #expect(core.draft(for: working).text == "half a thought, finished")
  }

  @Test func aSendEmptiesTheFieldAtOnce() async {
    let core = FakeWindow(.paired)
    let model = SessionModel(core: core, session: working)
    model.text = "Give it a quiet zone"
    let sending = Task { await model.send() }
    await Task.yield()
    #expect(model.text == "")
    #expect(core.draft(for: working).text == "")
    await sending.value
    #expect(model.banner == nil)
    #expect(model.text == "")
  }

  @Test func eachSendOrQueueIsCountedSoThatTheConversationGoesBackToItsFoot() async {
    let model = SessionModel(core: FakeWindow(.paired), session: working, failureStands: .seconds(3600))
    #expect(model.sent == 0)
    model.text = "   "
    await model.send()
    #expect(model.sent == 0, "nothing to send, so nothing sent")
    model.text = "Give it a quiet zone"
    await model.send()
    #expect(model.sent == 1)
    model.text = "And after that, the docs"
    await model.queue()
    #expect(model.sent == 2)
  }

  @Test func aRefusedSendStandsInTheBannerAndItsTextIsBackInTheField() async {
    let core = FakeWindow(.paired)
    let model = SessionModel(core: core, session: working, failureStands: .seconds(3600))
    model.text = "Please fail"
    await model.send()
    #expect(model.banner == "The server refused the prompt: its agent is not signed in")
    #expect(model.text == "Please fail")
    #expect(!model.popped)
    model.dismissBanner()
    #expect(model.banner == nil)
  }

  @Test func aSessionGonePopsTheScreenAndShowsNoBanner() async {
    let model = SessionModel(core: FakeWindow(.paired), session: working)
    model.text = "Is it gone?"
    await model.send()
    #expect(model.popped)
    #expect(model.banner == nil)
  }

  @Test func aQueuedPromptNoLongerThereSaysSoAndLeavesTheScreenUp() async {
    let model = SessionModel(core: FakeWindow(.paired), session: working, failureStands: .seconds(3600))
    await model.steerNow("no such prompt")
    #expect(model.banner == "That prompt is no longer queued")
    #expect(!model.popped)
    #expect(model.acting.isEmpty)
  }

  @Test func onAnUnreachableOriginASendFailsInTheBannerAndKeepsItsText() async {
    let model = SessionModel(core: FakeWindow(.unreachable), session: "homelab-key/2", failureStands: .seconds(3600))
    model.text = "Upgrade it"
    await model.send()
    #expect(model.banner == "The server did not answer in time")
    #expect(model.invalid == nil)
  }

  @Test func aSendNeverAnsweredKeepsItsTextAndTheLineSaysItMayHaveBeenSent() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: working, failureStands: .seconds(3600))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    model.text = "Unanswered, this one"
    await model.send()
    #expect(model.banner == "The server did not answer")
    #expect(model.text == "Unanswered, this one")
    for _ in 0..<100 where model.frame?.composer?.note == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.frame?.composer?.note == "The server did not answer, so this prompt may have been sent")
  }

  @Test func textGivenBackWinsOverWhatIsTypedBeforeTheFieldHearsOfIt() async throws {
    let core = FakeWindow(.paired)
    let model = SessionModel(core: core, session: working)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    model.text = "and then"
    // The core gives a Prompt back, and a keystroke reaches it before the field has heard.
    core.setDraft("and then", version: 0, for: working)
    FakeCore.giveBack("Tidy the build", in: core, to: working)
    core.setDraft("and then!", version: 0, for: working)
    #expect(core.draft(for: working).text == "Tidy the build\nand then!", "the core keeps what it gave back ahead")
    for _ in 0..<100 where !model.text.hasPrefix("Tidy the build") {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.text.hasPrefix("Tidy the build\n"), "the field took it in")
    model.text += " and the docs"
    #expect(core.draft(for: working).text == model.text, "once heard, the field's text is taken as it stands")
  }

  @Test func aStopThatWithdrawsAPromptPutsItBackInTheFieldAheadOfWhatIsWritten() async {
    let model = SessionModel(core: FakeWindow(.paired), session: "workstation-key/11")
    model.text = "and the changelog"
    await model.stop()
    #expect(model.text == "Note the floor in the pairing docs\nand the changelog")
    #expect(!model.stopping)
  }
}

@Suite @MainActor struct ApprovalModelTests {
  private let waiting = "workstation-key/3"

  /// Follows `model` until `shown` holds of it.
  private func until(_ model: SessionModel, _ shown: @MainActor (SessionModel) -> Bool) async throws {
    for _ in 0..<300 where !shown(model) {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(shown(model))
  }

  @Test func theApprovalTheFramePresentsIsTheSheetsItemAndADecisionDimsItUntilTheServerAnswers() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    guard case .approval(let approval) = try #require(model.presented).intervention else {
      Issue.record("an Approval presented")
      return
    }
    #expect(model.presented?.id == "approval:\(approval.reference)")

    let deciding = Task { await model.decide(approval.reference, .acceptOnce) }
    try await until(model) { $0.deciding == [approval.reference] }
    await deciding.value
    #expect(model.deciding.isEmpty)
    #expect(model.banner == nil)
    try await until(model) { $0.presented == nil }
    #expect(model.frame?.bar?.kind == .working)
  }

  @Test func swipingTheSheetAwayLeavesTheOrangeBarAndReviewBringsItBack() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    model.dismissInterventions()
    try await until(model) { $0.presented == nil }
    #expect(model.frame?.bar?.kind == .waiting)
    #expect(model.frame?.bar?.words == "Approval waiting")
    #expect(model.frame?.bar?.review == Review(label: "Review", opens: .interventions))
    #expect(model.frame?.bar?.since == nil)
    model.review()
    try await until(model) { $0.presented != nil }
  }

  @Test func eachDecisionUnderWayDimsItsOwnSheetUntilItsOwnAnswerComes() async throws {
    let model = SessionModel(core: FakeWindow(.several), session: "laptop-key/4")
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    let first = Task { await model.decide("approval-file-change", .decline) }
    try await until(model) { $0.deciding == ["approval-file-change"] }
    // Asked a second later, so its answer comes a second after the first's.
    try await Task.sleep(for: .seconds(1))
    let second = Task { await model.decide("approval-tool", .acceptOnce) }
    try await until(model) { $0.deciding == ["approval-file-change", "approval-tool"] }
    await first.value
    #expect(model.deciding == ["approval-tool"], "the first answered leaves the second dimmed")
    await second.value
    #expect(model.deciding.isEmpty)
  }

  @Test func aDecisionOnAnApprovalNoLongerWaitingStandsInTheBanner() async {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting, failureStands: .seconds(3600))
    await model.decide("no such approval", .decline)
    #expect(model.banner == "That approval is no longer waiting")
    #expect(model.deciding.isEmpty)
    #expect(!model.popped)
  }
}

/// Background time as a test holds it: each task begun and ended, in order.
@MainActor
private final class HeldTime: BackgroundTasks {
  private(set) var held: [String] = []
  /// What each time begun asked to be called should iOS take it back first, in the order it was begun.
  private(set) var expiries: [@MainActor @Sendable () -> Void] = []
  private var next = 1

  func begin(expired: @escaping @MainActor @Sendable () -> Void) -> UIBackgroundTaskIdentifier {
    defer { next += 1 }
    held.append("begin \(next)")
    expiries.append(expired)
    return UIBackgroundTaskIdentifier(rawValue: next)
  }

  func end(_ task: UIBackgroundTaskIdentifier) {
    held.append("end \(task.rawValue)")
  }
}

@Suite @MainActor struct BackgroundTimeTests {
  @Test func timeIsHeldOnlyWhileAnActIsUnderWayAndNeverTwice() async {
    let tasks = HeldTime()
    let (underWay, telling) = AsyncStream<Bool>.makeStream()
    for busy in [false, true, true, false, true] {
      telling.yield(busy)
    }
    telling.finish()
    await BackgroundTime(tasks: tasks).follow(underWay)
    #expect(tasks.held == ["begin 1", "end 1", "begin 2", "end 2"], "and let go as the stream ends")
  }

  @Test func timeIOSTakesBackIsEndedAndHeldAfreshByTheNextAct() async {
    let tasks = HeldTime()
    let time = BackgroundTime(tasks: tasks)
    let (underWay, telling) = AsyncStream<Bool>.makeStream()
    let following = Task { await time.follow(underWay) }
    telling.yield(true)
    while tasks.held.isEmpty { await Task.yield() }
    tasks.expiries[0]()
    #expect(tasks.held == ["begin 1", "end 1"], "ended as iOS takes it back")
    telling.yield(false)
    telling.yield(true)
    telling.finish()
    await following.value
    #expect(tasks.held == ["begin 1", "end 1", "begin 2", "end 2"], "never ended twice")
  }

  @Test func expiryCallsHandlerBeforeEndingBackgroundTask() async {
    let tasks = HeldTime()
    var events: [String] = []
    let time = BackgroundTime(tasks: tasks, onExpired: { events.append("expired") })
    let (underWay, telling) = AsyncStream<Bool>.makeStream()
    let following = Task { await time.follow(underWay) }
    telling.yield(true)
    while tasks.held.isEmpty { await Task.yield() }
    tasks.expiries[0]()
    #expect(events == ["expired"])
    #expect(tasks.held == ["begin 1", "end 1"])
    telling.finish()
    await following.value
  }

  @Test func theFakeSaysAnActIsUnderWayWhileOneRuns() async {
    let core = FakeWindow(.paired)
    var heard = core.device.actsUnderWay().makeAsyncIterator()
    #expect(await heard.next() == false)
    let opened = core.openSession("workstation-key/1")
    let sending = Task { try? await opened.send("Steer it") }
    #expect(await heard.next() == true)
    #expect(await heard.next() == false)
    await sending.value
  }
}

/// Two scenes of the app, and what the core is told of the front as their phases change.
@MainActor private final class TwoScenes {
  private(set) var told: [Front.Change] = []
  let one = NSObject()
  let other = NSObject()
  private var front: Front?

  init() {
    front = Front { [unowned self] in told.append($0) }
  }

  /// What is told as `scene` goes through `phases`, one after another; nil is the scene going.
  func telling(_ scene: NSObject, _ phases: ScenePhase?...) -> [Front.Change] {
    told = []
    for phase in phases {
      front?.scene(ObjectIdentifier(scene), became: phase)
    }
    return told
  }
}

@Suite @MainActor struct FrontTests {
  @Test func oneSceneGoingToTheBackgroundTellsNothingWhileTheOtherStaysActive() {
    let scenes = TwoScenes()
    #expect(scenes.telling(scenes.one, .inactive, .active) == [.came])
    #expect(scenes.telling(scenes.other, .inactive, .active) == [], "the app was in front already")
    #expect(scenes.telling(scenes.other, .inactive, .background) == [])
    #expect(scenes.telling(scenes.other, .inactive, .active) == [], "and never left it")
  }

  @Test func bothScenesGoneIsToldOnceAndTheFirstBackIsToldOnce() {
    let scenes = TwoScenes()
    _ = scenes.telling(scenes.one, .inactive, .active)
    _ = scenes.telling(scenes.other, .inactive, .active)

    #expect(scenes.telling(scenes.one, .inactive) == [])
    #expect(scenes.telling(scenes.other, .inactive) == [], "neither is active, and both are on screen")
    #expect(scenes.telling(scenes.one, .background) == [])
    #expect(scenes.telling(scenes.other, .background) == [.left])

    #expect(scenes.telling(scenes.other, .inactive, .active) == [.came])
    #expect(scenes.telling(scenes.one, .inactive, .active) == [])
  }

  @Test func aSceneThatGoesWithoutABackgroundHoldsTheFrontForNothing() {
    let scenes = TwoScenes()
    _ = scenes.telling(scenes.one, .inactive, .active)
    _ = scenes.telling(scenes.other, .inactive, .active)
    #expect(scenes.telling(scenes.one, nil) == [])
    #expect(scenes.telling(scenes.other, .inactive, .background) == [.left], "the one gone is not waited for")
    #expect(scenes.telling(scenes.other, nil) == [], "left already")
  }

  @Test func oneSceneAloneIgnoresTransientOverlaysAndTellsOnGenuineBackgroundAndReturn() {
    let scenes = TwoScenes()
    #expect(scenes.telling(scenes.one, .inactive, .active) == [.came])
    #expect(
      scenes.telling(scenes.one, .inactive, .active) == [],
      "transient system overlay never left foreground (ADR-0123)")
    #expect(scenes.telling(scenes.one, .inactive, .background) == [.left])
    #expect(scenes.telling(scenes.one, .inactive, .background) == [])
    #expect(scenes.telling(scenes.one, .inactive, .active) == [.came])
  }

  @Test func unreachableFakeFrameKeepsComposerEditableWhileDisablingStaleActions() async {
    let window = FakeWindow(.unreachable)
    let opened = window.openSession("homelab-key/2")
    var iterator = opened.frame().makeAsyncIterator()
    let frame = await iterator.next()
    #expect(frame?.composer != nil, "composer stays visible for editable drafts")
    #expect(frame?.composer?.canSend == false, "Send disabled immediately while unreachable")
    #expect(frame?.composer?.unreachable != nil)
    #expect(frame?.bar?.since == nil, "elapsed time frozen while stale")
    #expect(frame?.bar?.stop == nil, "Stop disabled while stale")
    #expect(frame?.intervention == nil, "interventions hidden while stale")
    #expect(frame?.watchControls == nil, "watch controls hidden while stale")
  }
}

@Suite @MainActor struct AppFollowerTests {
  /// Waits until `done` holds, for as long as a moment.
  private func until(_ done: () -> Bool) async throws {
    for _ in 0..<300 where !done() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(done())
  }

  @Test func backgroundTimeIsHeldWhileAnActIsUnderWayUntilTheFollowerGoes() async throws {
    let core = FakeWindow(.paired)
    let device = core.fake
    let tasks = HeldTime()
    var made = 0
    func make() -> any BackgroundTasks {
      made += 1
      return tasks
    }
    var follower: AppFollower? = AppFollower(scenes: NotificationCenter())
    follower?.follow(device, tasks: make())
    try await until { made == 1 }

    let opened = core.openSession("workstation-key/1")
    try? await opened.send("Steer it")
    try await until { tasks.held == ["begin 1", "end 1"] }

    weak let gone = follower
    follower = nil
    #expect(gone == nil, "nothing it follows with keeps it")
    try await Task.sleep(for: .milliseconds(50))
    try? await opened.send("Steer it")
    try await Task.sleep(for: .milliseconds(50))
    #expect(tasks.held == ["begin 1", "end 1"])
  }
}

@Suite @MainActor struct TryAgainModelTests {
  /// The slim row the fake's listing gives the Remote `name`.
  private func row(on core: FakeWindow, _ name: String) async throws -> UnreachableRow {
    var listings = core.listing().makeAsyncIterator()
    let listing = try #require(await listings.next())
    return try #require(listing.unreachable.first { $0.words.hasPrefix(name) || name.isEmpty })
  }

  @Test func aRemoteThatAnswersAgainIsSaidToAndLeavesTheListing() async throws {
    let core = FakeWindow(.unreachable)
    let row = try await row(on: core, "homelab")
    #expect(row.sheet.hint == .localNetwork)
    #expect(row.sheet.openSettings == "Open Settings")
    let model = TryAgainModel(core: core, remote: row.remote)

    let trying = Task { await model.tryAgain() }
    await Task.yield()
    #expect(model.trying, "it takes no second try meanwhile")
    #expect(await trying.value)
    #expect(!model.trying)
    #expect(model.failure == nil)
    var listings = core.listing().makeAsyncIterator()
    #expect(try #require(await listings.next()).unreachable.isEmpty)
  }

  @Test func aRemoteStillUnreachableSaysWhyInTheCoresWords() async throws {
    let core = FakeWindow(.offline)
    let row = try await row(on: core, "")
    #expect(row.words == "Server unreachable", "one server is never named")
    #expect(row.sheet.hint == .noNetwork)
    #expect(row.sheet.openSettings == nil)
    let model = TryAgainModel(core: core, remote: row.remote)

    #expect(await model.tryAgain() == false)
    #expect(model.failure == "This phone has no network connection")
    #expect(!model.trying)
  }
}

@Suite struct QuestionnaireDraftTests {
  private func question(
    _ choices: [String] = [], multiple: Bool = false, field: AnswerField? = nil, required: Bool = true,
    secret: Bool = false
  ) -> PendingQuestion {
    PendingQuestion(
      position: "Question", heading: nil, text: "Which?", hint: nil,
      choices: choices.map { ChoiceCard(choice: $0, label: $0, description: nil, badge: nil) }, multiple: multiple,
      field: field, skip: required ? nil : "Skip", secret: secret ? "Answered (secret)" : nil)
  }

  private func questionnaire(_ questions: PendingQuestion...) -> PendingQuestionnaire {
    PendingQuestionnaire(
      reference: "questionnaire", questions: questions, note: nil, decline: "Decline", next: "Next",
      send: "Send answers", back: "Back")
  }

  private func field(combines: Bool, secure: Bool = false) -> AnswerField {
    AnswerField(label: combines ? "Additional text" : "Answer", combines: combines, secure: secure)
  }

  @Test func oneChoiceReplacesAnotherAndSeveralMayBeTakenWhereTheQuestionTakesSeveral() {
    let one = question(["staging", "local"])
    let several = question(["unit", "soak"], multiple: true)
    var draft = QuestionnaireDraft(questionnaire(one, several))
    draft.choose("staging", of: one)
    draft.choose("local", of: one)
    #expect(draft.taken("local") && !draft.taken("staging"))
    draft.choose("local", of: one)
    #expect(!draft.taken("local"), "taken again, it is let go")
    draft.choose("staging", of: one)
    #expect(draft.next(questionnaire(one, several)) == false)
    draft.choose("unit", of: several)
    draft.choose("soak", of: several)
    #expect(draft.taken("unit") && draft.taken("soak"))
    #expect(draft.answers.map(\.choices) == [["staging"], ["unit", "soak"]])
  }

  @Test func writingBesideAChoiceKeepsBothAndOtherwiseEachClearsTheOther() {
    let beside = question(["staging"], field: field(combines: true))
    var draft = QuestionnaireDraft(questionnaire(beside))
    draft.choose("staging", of: beside)
    draft.write("after lunch", of: beside)
    #expect(draft.taken("staging") && draft.written == "after lunch", "both stand")

    let instead = question(["staging"], field: field(combines: false))
    var other = QuestionnaireDraft(questionnaire(instead))
    other.choose("staging", of: instead)
    other.write("the old box", of: instead)
    #expect(!other.taken("staging"), "writing clears the choice")
    other.choose("staging", of: instead)
    #expect(other.written.isEmpty, "choosing clears the text")
    #expect(other.taken("staging"))
  }

  @Test func aRequiredQuestionHoldsNextUntilAnsweredAndOneNotRequiredIsSkipped() {
    let required = question(field: field(combines: false))
    let optional = question(["unit"], required: false)
    let asked = questionnaire(required, optional)
    var draft = QuestionnaireDraft(asked)
    #expect(!draft.goesOn(asked))
    #expect(draft.next(asked) == false)
    #expect(draft.page == 0, "Next is held")
    draft.write("   ", of: required)
    #expect(!draft.goesOn(asked), "blanks answer nothing")
    draft.write("staging", of: required)
    #expect(draft.goesOn(asked))
    #expect(draft.next(asked) == false)
    #expect(draft.page == 1)
    #expect(draft.onLast(asked))
    #expect(draft.goesOn(asked), "one not required goes on unanswered")
    draft.choose("unit", of: optional)
    draft.skip(asked)
    #expect(draft.page == 1, "Skip on the last page stays, for Send answers alone sends")
    #expect(!draft.taken("unit"), "it leaves its Question unanswered")
    #expect(draft.answers == [GivenAnswer(choices: [], text: "staging"), GivenAnswer(choices: [], text: "")])
    #expect(draft.next(asked) == true, "Send answers sends")
  }

  @Test func aSecretLeftBehindReadsAnsweredAndShowsNothingOfItUntilReplaced() {
    let secret = question(["prod"], field: field(combines: true, secure: true), required: false, secret: true)
    let after = question(["unit"])
    let asked = questionnaire(secret, after)
    var draft = QuestionnaireDraft(asked)
    draft.choose("prod", of: secret)
    draft.write("hunter2", of: secret)
    #expect(!draft.sealed, "while it is written it is the reader's own")
    _ = draft.next(asked)
    draft.back()
    #expect(draft.sealed)
    #expect(draft.readsSecret)
    #expect(draft.written.isEmpty && !draft.taken("prod"), "nothing of it is shown again")
    #expect(draft.answers[0] == GivenAnswer(choices: ["prod"], text: "hunter2"), "it is still given")
    draft.write("", of: secret)
    #expect(draft.sealed, "an empty field changes nothing")
    draft.write("s", of: secret)
    #expect(!draft.sealed)
    #expect(draft.answers[0] == GivenAnswer(choices: [], text: "s"), "replaced whole")
  }

  @Test func aSecretsChoiceTakenMarksNoCardAndReadsAnswered() {
    let secret = question(["prod", "staging"], required: false, secret: true)
    var draft = QuestionnaireDraft(questionnaire(secret))
    #expect(!draft.readsSecret)
    draft.choose("prod", of: secret)
    #expect(!draft.taken("prod"), "no card shows which was taken")
    #expect(draft.readsSecret)
    #expect(draft.answers[0] == GivenAnswer(choices: ["prod"], text: ""), "it is still given")
  }

  @Test func aSecretWrittenIsSealedWhenTheSheetIsSetAside() {
    let secret = question(field: field(combines: false, secure: true), required: false, secret: true)
    let open = question(field: field(combines: false))
    var draft = QuestionnaireDraft(questionnaire(secret))
    draft.write("hunter2", of: secret)
    draft.setAside()
    #expect(draft.sealed && draft.readsSecret && draft.written.isEmpty)
    var plain = QuestionnaireDraft(questionnaire(open))
    plain.write("staging", of: open)
    plain.setAside()
    #expect(!plain.sealed && plain.written == "staging", "only a secret is sealed")
  }

  @Test func backReturnsToThePageBeforeKeepingWhatWasGiven() {
    let first = question(["staging"])
    let second = question(["unit"])
    let asked = questionnaire(first, second)
    var draft = QuestionnaireDraft(asked)
    draft.back()
    #expect(draft.page == 0)
    draft.choose("staging", of: first)
    _ = draft.next(asked)
    draft.choose("unit", of: second)
    draft.back()
    #expect(draft.page == 0 && draft.taken("staging"))
    _ = draft.next(asked)
    #expect(draft.taken("unit"))
  }
}

@Suite @MainActor struct QuestionnaireModelTests {
  private let waiting = "workstation-key/13"

  private func until(_ model: SessionModel, _ shown: @MainActor (SessionModel) -> Bool) async throws {
    for _ in 0..<300 where !shown(model) {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(shown(model))
  }

  private func presented(_ model: SessionModel) throws -> PendingQuestionnaire {
    guard case .questionnaire(let questionnaire) = try #require(model.presented).intervention else {
      throw CancellationError()
    }
    return questionnaire
  }

  @Test func halfGivenAnswersAreKeptWhileItWaitsBehindReview() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    let questionnaire = try presented(model)
    #expect(model.presented?.id == "questionnaire:\(questionnaire.reference)")
    let machine = questionnaire.questions[0]
    model.changeDraft(of: questionnaire) { $0.choose("local", of: machine) }
    model.changeDraft(of: questionnaire) { $0.write("after lunch", of: machine) }
    #expect(model.changeDraft(of: questionnaire) { $0.next(questionnaire) } == false)

    model.dismissInterventions()
    try await until(model) { $0.presented == nil }
    #expect(model.frame?.bar?.words == "Questionnaire waiting")
    #expect(model.frame?.bar?.review == Review(label: "Review", opens: .interventions))
    model.review()
    try await until(model) { $0.presented != nil }
    let kept = model.draft(of: try presented(model))
    #expect(kept.page == 1, "on the page it was left on")
    #expect(kept.answers[0] == GivenAnswer(choices: ["local"], text: "after lunch"))
  }

  @Test func answersSentDimTheSheetUntilTheServerAnswersAndGoWithIt() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    let questionnaire = try presented(model)
    model.changeDraft(of: questionnaire) { $0.choose("staging", of: questionnaire.questions[0]) }
    let sending = Task { await model.sendAnswers(questionnaire) }
    try await until(model) { $0.answering == [questionnaire.reference] }
    await sending.value
    #expect(model.answering.isEmpty)
    #expect(model.banner == nil)
    #expect(model.questionnaireDrafts.isEmpty, "what was given goes once it is answered")
    try await until(model) { $0.presented == nil }
    #expect(model.frame?.bar?.kind == .working)
  }

  @Test func answersRefusedStandInTheBannerAndAsItAsksAgainWhatWasGivenIsKept() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting, failureStands: .seconds(3600))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    let questionnaire = try presented(model)
    model.changeDraft(of: questionnaire) { $0.write("fail, please", of: questionnaire.questions[0]) }
    await model.sendAnswers(questionnaire)
    #expect(model.banner == "The agent did not take the answers.")
    try await until(model) { (try? presented($0).note) != nil }
    #expect(
      try presented(model).note == "Your answers were not delivered. Look them over and send them again.")
    #expect(model.draft(of: questionnaire).answers[0].text == "fail, please", "kept to send again")
  }

  @Test func aSecretWrittenThenSwipedAwayReadsAnsweredWhenReviewed() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    let questionnaire = try presented(model)
    model.changeDraft(of: questionnaire) { $0.choose("staging", of: questionnaire.questions[0]) }
    _ = model.changeDraft(of: questionnaire) { $0.next(questionnaire) }
    _ = model.changeDraft(of: questionnaire) { $0.next(questionnaire) }
    model.changeDraft(of: questionnaire) { $0.write("hunter2", of: questionnaire.questions[2]) }
    model.dismissInterventions()
    try await until(model) { $0.presented == nil }
    model.review()
    try await until(model) { $0.presented != nil }
    let kept = model.draft(of: try presented(model))
    #expect(kept.page == 2 && kept.readsSecret && kept.written.isEmpty)
  }

  @Test func whatWasHalfGivenGoesOnceTheFrameNoLongerListsItLive() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    let questionnaire = try presented(model)
    model.changeDraft(of: questionnaire) { $0.choose("local", of: questionnaire.questions[0]) }
    model.dismissInterventions()
    try await until(model) { $0.presented == nil }
    #expect(model.questionnaireDrafts.keys.contains(questionnaire.reference), "dismissed, it is kept")
    // The Turn stopped, the Questionnaire waits on no one, and what was given goes with it.
    await model.stop()
    try await until(model) { $0.frame?.waiting.isEmpty == true }
    #expect(model.questionnaireDrafts.isEmpty)
  }

  @Test func declinedItGoesWhole() async throws {
    let model = SessionModel(core: FakeWindow(.paired), session: waiting)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.presented != nil }
    await model.decline(try presented(model))
    #expect(model.banner == nil)
    try await until(model) { $0.presented == nil }
  }
}

@Suite @MainActor struct KeptDraftTests {
  /// Follows `model` until the Landing stands, for as long as a moment.
  private func landed(_ model: NewSessionModel) async throws {
    for _ in 0..<200 where model.landing == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(model.landing != nil)
  }

  /// The new-session screen over `core`, followed until its Landing stands, and what follows it.
  private func screen(over core: any WindowCore) async throws -> (NewSessionModel, Task<Void, Never>) {
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    try await landed(model)
    return (model, following)
  }

  @Test func whatTheLandingsFieldHeldAsTheAppLeftTheFrontIsInItTheNextRunOverTheLiveCore() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(in: base)
    let store = MemoryPhoneBlobStore()
    do {
      let core = try openLiveCore(in: directory, store: store)
      let (model, following) = try await screen(over: core.window())
      model.text = "half a thought"
      core.leftFront()
      following.cancel()
      await following.value
    }
    #expect(
      FileManager.default.fileExists(atPath: directory.appending(path: "drafts.json").path(percentEncoded: false)),
      "kept in the core's directory")

    let core = try openLiveCore(in: directory, store: store)
    let (model, following) = try await screen(over: core.window())
    defer { following.cancel() }
    #expect(model.text == "half a thought")
  }

  @Test func theFakeKeepsItsDraftsInTheFileItIsGivenAsTheAppLeavesTheFront() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let file = base.appending(path: "drafts.json")
    let core = FakeWindow(.composing, keepingDraftsIn: file)
    core.setDraft("half a thought", version: 0, for: FakeOpenedSession.landingDraft)
    core.setDraft("  ", version: 0, for: "workstation-key/1")
    #expect(!FileManager.default.fileExists(atPath: file.path(percentEncoded: false)), "not before it leaves")
    core.device.leftFront()

    let again = FakeWindow(.composing, keepingDraftsIn: file)
    #expect(
      again.draft(for: FakeOpenedSession.landingDraft)
        == Draft(text: "half a thought", version: 0, given: [], writtenHere: true))
    let (model, following) = try await screen(over: again)
    defer { following.cancel() }
    #expect(model.text == "half a thought")
    #expect(FakeWindow(.composing).draft(for: FakeOpenedSession.landingDraft).text == "", "kept only where told to")
  }
}

@Suite @MainActor struct UncertainPromptRetryTests {
  private let working = "workstation-key/1"
  private let settled = "workstation-key/7"

  private func scratch() throws -> URL {
    let url = FileManager.default.temporaryDirectory.appending(path: "shaman-uncertain-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
  }

  private func until(_ condition: @MainActor () -> Bool) async throws {
    for _ in 0..<300 where !condition() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(condition())
  }

  /// Exercises the REAL Rust `ThinClient` (`LiveCore`) compiled for iOS Simulator across UniFFI:
  /// persisted uncertain prompt metadata, separate pending + later typing, legacy draft without ID,
  /// edit invalidation, and simultaneous windows sharing one device draft.
  @Test func liveCorePreservesUncertainMetadataKeepsLaterTypingDistinctAndClearsIdOnEdit() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let directory = try CoreDirectory.prepare(in: base)
    let store = MemoryPhoneBlobStore()

    let remotePin = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    let remotesJson = """
      [
        {
          "name": "desk",
          "fingerprint": "\(remotePin)",
          "ways": [
            { "direct": "192.168.10.20:7777" }
          ],
          "status": "available",
          "server_pin": "\(remotePin)",
          "answered": []
        }
      ]
      """
    try Data(remotesJson.utf8).write(to: directory.appending(path: "remotes.json"))

    let uncertainSession = UUID().uuidString.lowercased()
    let pendingSession = UUID().uuidString.lowercased()
    let legacySession = UUID().uuidString.lowercased()
    let uncertainKey = "\(remotePin)/\(uncertainSession)"
    let pendingKey = "\(remotePin)/\(pendingSession)"
    let legacyKey = "\(remotePin)/\(legacySession)"
    let originalPromptId = UUID().uuidString.lowercased()
    let pendingPromptId = UUID().uuidString.lowercased()

    let seeded: [String: Any] = [
      uncertainKey: [
        "text": "Retry me unchanged",
        "maybe_sent": true,
        "uncertain": [
          "id": originalPromptId,
          "text": "Retry me unchanged",
          "delivery": "steer",
          "remote": remotePin,
          "session_id": uncertainSession,
        ],
      ],
      pendingKey: [
        "text": "Later typing kept separate",
        "maybe_sent": true,
        "pending": [
          [
            "id": pendingPromptId,
            "text": "In flight prompt",
            "delivery": "queue",
            "remote": remotePin,
            "session_id": pendingSession,
          ]
        ],
      ],
      legacyKey: [
        "text": "Legacy uncertain text",
        "maybe_sent": true,
      ],
    ]
    let draftsURL = directory.appending(path: "drafts.json")
    try JSONSerialization.data(withJSONObject: seeded).write(to: draftsURL, options: .atomic)

    let core = try openLiveCore(in: directory, store: store)
    let firstWindow = core.window()
    let secondWindow = core.window()

    // 1. All three persisted forms reload cleanly on the simulator's real Rust core.
    #expect(firstWindow.draft(for: uncertainKey).text == "Retry me unchanged")
    #expect(firstWindow.draft(for: pendingKey).text == "In flight prompt\nLater typing kept separate")
    #expect(firstWindow.draft(for: legacyKey).text == "Legacy uncertain text")

    // 2. Writing unchanged text keeps the preserved uncertain prompt ID on disk.
    firstWindow.setDraft("Retry me unchanged", version: 0, for: uncertainKey)
    core.leftFront()
    let beforeEdit = try #require(
      JSONSerialization.jsonObject(with: try Data(contentsOf: draftsURL)) as? [String: [String: Any]]
    )
    let persistedUncertain = try #require(beforeEdit[uncertainKey]?["uncertain"] as? [String: Any])
    #expect(persistedUncertain["id"] as? String == originalPromptId)
    #expect(persistedUncertain["delivery"] as? String == "steer")
    #expect(persistedUncertain["remote"] as? String == remotePin)
    #expect(persistedUncertain["session_id"] as? String == uncertainSession)
    // Legacy draft preserves text without fabricating an ID.
    #expect(beforeEdit[legacyKey]?["uncertain"] == nil)
    #expect(beforeEdit[legacyKey]?["text"] as? String == "Legacy uncertain text")

    // 3. A newer edit from the second simultaneous window clears the preserved uncertain ID.
    secondWindow.setDraft("Retry me edited", version: 0, for: uncertainKey)
    core.leftFront()
    let afterEdit = try #require(
      JSONSerialization.jsonObject(with: try Data(contentsOf: draftsURL)) as? [String: [String: Any]]
    )
    #expect(afterEdit[uncertainKey]?["text"] as? String == "Retry me edited")
    #expect(afterEdit[uncertainKey]?["uncertain"] == nil, "an edit clears the old prompt ID")
  }

  @Test func unansweredPromptPersistsAcrossRelaunchAndUnchangedRetryReusesItsId() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let file = base.appending(path: "drafts.json")

    let firstCore = FakeCore(.paired, keepingDraftsIn: file)
    let firstWindow = FakeWindow(over: firstCore)
    let firstModel = SessionModel(core: firstWindow, session: settled, failureStands: .seconds(3600))
    let firstFollow = Task { await firstModel.follow() }
    firstModel.text = "Unanswered, retry unchanged"
    await firstModel.send()
    #expect(firstModel.text == "Unanswered, retry unchanged")
    try await until {
      firstModel.frame?.composer?.note == "The server did not answer, so this prompt may have been sent"
    }
    let originalId = try #require(firstCore.acts.uncertainPrompt(for: settled)).id
    firstCore.leftFront()
    firstFollow.cancel()
    await firstFollow.value

    // Relaunch against the same drafts file: text & uncertainty survive with no auto-send.
    let secondCore = FakeCore(.paired, keepingDraftsIn: file)
    let secondWindow = FakeWindow(over: secondCore)
    let secondModel = SessionModel(core: secondWindow, session: settled, failureStands: .seconds(3600))
    let secondFollow = Task { await secondModel.follow() }
    defer { secondFollow.cancel() }
    #expect(secondModel.text == "Unanswered, retry unchanged")
    #expect(secondCore.acts.uncertainPrompt(for: settled)?.id == originalId)
    try await until {
      secondModel.conversation.read
        && secondModel.frame?.composer?.note == "The server did not answer, so this prompt may have been sent"
    }

    // Explicit unchanged retry succeeds cleanly with the original ID and clears note & draft.
    await secondModel.send()
    #expect(secondModel.banner == nil)
    #expect(secondModel.text == "")
    #expect(secondCore.acts.uncertainPrompt(for: settled) == nil)
    try await until {
      secondModel.frame?.composer?.note == nil
        && secondModel.conversation.shown.contains { $0.id == "sent-\(originalId)" }
    }
  }

  @Test func editChangedDeliveryRefusalSimultaneousWindowsLegacyAndRemovalAreHandled() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let file = base.appending(path: "drafts.json")

    // 1. Legacy [String: String] draft preserves text without claiming an old ID.
    try JSONEncoder().encode([working: "Legacy text"]).write(to: file, options: .atomic)
    let core = FakeCore(.several, keepingDraftsIn: file)
    let firstWindow = FakeWindow(over: core)
    let secondWindow = FakeWindow(over: core)
    #expect(firstWindow.draft(for: working).text == "Legacy text")
    #expect(core.acts.uncertainPrompt(for: working) == nil)

    // 2. Refusal does not record an uncertain prompt.
    let model = SessionModel(core: firstWindow, session: working, failureStands: .seconds(3600))
    model.text = "Please fail"
    await model.send()
    #expect(model.text == "Please fail")
    #expect(core.acts.uncertainPrompt(for: working) == nil)

    // 3. Unanswered steer -> changed delivery to queue starts a fresh prompt (fails as a new unanswered queue!).
    model.text = "Unanswered delivery switch"
    await model.send()
    let steerId = try #require(core.acts.uncertainPrompt(for: working)).id
    await model.queue()
    let queueId = try #require(core.acts.uncertainPrompt(for: working)).id
    #expect(queueId != steerId, "changed delivery starts a new prompt ID")

    // 4. Simultaneous second window retries the queued prompt unchanged -> reuses queueId!
    let otherModel = SessionModel(core: secondWindow, session: working, failureStands: .seconds(3600))
    #expect(otherModel.text == "Unanswered delivery switch")
    await otherModel.queue()
    #expect(otherModel.banner == nil, "window 2 unchanged queue retry succeeded with preserved ID")
    #expect(core.acts.uncertainPrompt(for: working) == nil)

    // 5. Edit clears preserved ID.
    model.text = "Unanswered edit check"
    await model.send()
    #expect(core.acts.uncertainPrompt(for: working) != nil)
    model.text = "Edited wording"
    #expect(core.acts.uncertainPrompt(for: working) == nil)

    // 6. Removing the remote removes its uncertain draft from memory and disk.
    model.text = "Unanswered before removal"
    await model.send()
    #expect(core.acts.uncertainPrompt(for: working) != nil)
    var serversIter = core.servers().makeAsyncIterator()
    let workstationRow = try #require(await serversIter.next()?.remotes.first { $0.name == "workstation" })
    try await core.removeRemote(workstationRow.remote)
    #expect(firstWindow.draft(for: working).text == "")
    #expect(core.acts.uncertainPrompt(for: working) == nil)
  }

  @Test func simultaneousWindowEchoBetweenEmptyAndSendPreservesRetryIdAndSoleSendReconstructsQueue() async throws {
    let core = FakeCore(.paired)
    let firstWindow = FakeWindow(over: core)
    let secondWindow = FakeWindow(over: core)

    // 1. Simultaneous-window echo race: Window 1 empties before send while Window 2 echoes the unchanged text.
    let firstModel = SessionModel(core: firstWindow, session: working, failureStands: .seconds(3600))
    firstModel.text = "Unanswered window echo"
    await firstModel.send()
    let originalId = try #require(core.acts.uncertainPrompt(for: working)).id
    let version = firstWindow.draft(for: working).version
    firstWindow.setDraft("", version: version, for: working)
    secondWindow.setDraft("Unanswered window echo", version: version, for: working)
    let opened = firstWindow.openSession(working)
    try await opened.send("Unanswered window echo")
    #expect(core.acts.uncertainPrompt(for: working) == nil, "unchanged retry survived window 2 echo")

    // 2. Persisted Queue prompt retried via sole Send on an idle session reconstructs Queue + original ID.
    let settledModel = SessionModel(core: firstWindow, session: settled, failureStands: .seconds(3600))
    settledModel.text = "Unanswered queued then idle"
    await settledModel.queue()
    let queuedPrompt = try #require(core.acts.uncertainPrompt(for: settled))
    #expect(queuedPrompt.delivery == .queue)
    #expect(queuedPrompt.id != originalId)

    let retryModel = SessionModel(core: firstWindow, session: settled, failureStands: .seconds(3600))
    let following = Task { await retryModel.follow() }
    defer { following.cancel() }
    try await until { retryModel.conversation.read }
    #expect(retryModel.text == "Unanswered queued then idle")
    await retryModel.send()
    #expect(retryModel.banner == nil, "sole send on idle session reconstructed persisted queue retry")
    #expect(retryModel.text == "")
    #expect(core.acts.uncertainPrompt(for: settled) == nil)
    try await until { retryModel.conversation.shown.contains { $0.id == "sent-\(queuedPrompt.id)" } }
  }
}

@Suite @MainActor struct NewSessionModelTests {
  /// Follows `model` until `shown` holds of it, for as long as a moment.
  private func until(_ model: NewSessionModel, _ shown: @MainActor (NewSessionModel) -> Bool) async throws {
    for _ in 0..<200 where !shown(model) {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(shown(model))
  }

  @Test func theScreenOpensOnTheLandingsOwnDraftAndHandsTheCoreEachChange() async throws {
    let core = FakeWindow(.composing)
    core.setDraft("half a thought", version: 0, for: FakeOpenedSession.landingDraft)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    #expect(model.landing?.place == "shaman", "with one Remote no Origin is named")
    #expect(model.landing?.agent == nil, "the selector says the Agent where it stands")
    #expect(model.landing?.models?.tiles.first?.detail == "Claude · high · default")
    #expect(model.text == "half a thought")
    model.text = "half a thought, finished"
    #expect(core.draft(for: FakeOpenedSession.landingDraft).text == "half a thought, finished")
    #expect(core.draft(for: "workstation-key/1").text == "", "a draft of its own")
  }

  @Test func shownAgainTheScreenHoldsWhatItsDraftHasComeToHold() async throws {
    let core = FakeWindow(.composing)
    let draft = FakeOpenedSession.landingDraft
    let model = NewSessionModel(core: core)
    var following = Task { await model.follow() }
    try await until(model) { $0.landing != nil }
    model.text = "half a thought"
    following.cancel()
    await following.value
    // As another new-session screen's field changes it meanwhile, the draft being the one they share.
    core.setDraft("half a thought, finished", version: core.draft(for: draft).version, for: draft)
    #expect(model.text == "half a thought")
    following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.text == "half a thought, finished" }
  }

  @Test func sendingTurnsTheScreenIntoTheSessionBegunAndEmptiesTheDraft() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    var adopted: SessionModel?
    model.adopted = { adopted = $0 }
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    model.text = "Tidy the build"
    model.send()
    let begun = try #require(model.begun)
    #expect(adopted === begun, "the navigation stack holds it")
    #expect(begun.session.hasPrefix("workstation-key/"), "under the identity the core chose")
    #expect(model.text == "")
    #expect(core.draft(for: FakeOpenedSession.landingDraft).text == "")
  }

  /// The tiles of `model`'s selector as they read, the one chosen marked.
  private func tiles(_ model: NewSessionModel) -> [String] {
    (model.landing?.models?.tiles ?? []).map { "\($0.chosen ? "> " : "")\($0.name), \($0.detail)" }
  }

  @Test func aTileChoosesItsCombinationWholeAndAModelChosenInTheSheetStandsAmongTheTiles() async throws {
    let model = NewSessionModel(core: FakeWindow(.composing))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    #expect(
      tiles(model) == [
        "> Fable 5.2, Claude · high · default", "Opus 5.5, Claude · xhigh · Fast",
        "GPT-5.2 Codex, Codex · medium · normal",
      ])
    #expect(model.landing?.models?.other == "Other model")

    let opus = try #require(model.landing?.models?.tiles[1].id)
    model.chooseTile(opus)
    try await until(model) { tiles($0)[1].hasPrefix("> ") }
    #expect(tiles(model).filter { $0.hasPrefix("> ") }.count == 1)

    model.chooseModel("claude/sonnet-5-5")
    try await until(model) { tiles($0)[1] == "> Sonnet 5.5, Claude · medium" }
    #expect(tiles(model)[2] == "Opus 5.5, Claude · xhigh · Fast", "what was chosen stands second")
    let sheet = try #require(model.landing?.models?.sheet)
    #expect(sheet.providers.map(\.name) == ["Claude", "Codex", "Copilot"])
    #expect(sheet.providers[0].models.filter(\.chosen).map(\.name) == ["Sonnet 5.5"])
    #expect(sheet.options.map(\.label) == ["Effort"], "the options of the Model chosen")

    model.chooseOption("effort", choice: "high")
    try await until(model) { tiles($0)[1] == "> Sonnet 5.5, Claude · high" }
    model.chooseModel("claude/fable-5-2")
    model.toggleOption("fast", on: true)
    try await until(model) { tiles($0)[1] == "> Fable 5.2, Claude · high · Fast" }
    #expect(model.refusedModel == nil)
  }

  @Test func aModelThatCannotBeChosenIsRefusedSayingWhyAndTheSheetIsSearched() async throws {
    let model = NewSessionModel(core: FakeWindow(.composing))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    let copilot = try #require(model.landing?.models?.sheet.providers.last)
    #expect(copilot.models.last?.line == "Unavailable", "why, in the line's place")
    #expect(copilot.models.last?.available == false)
    #expect(model.landing?.models?.sheet.title == "Model")
    model.chooseModel("copilot/gemini")
    #expect(model.refusedModel == "Unavailable")
    #expect(tiles(model).first?.hasPrefix("> ") == true, "what was chosen stays chosen")
    model.chooseModel("codex/gpt")
    #expect(model.refusedModel == nil, "until a choice is taken")

    model.searchModels("codex")
    try await until(model) { $0.landing?.models?.sheet.providers.map(\.name) == ["Codex"] }
    model.searchModels("5.2 MINI")
    try await until(model) { $0.landing?.models?.sheet.providers.flatMap(\.models).map(\.name) == ["GPT-5.2 mini"] }
    model.searchModels("nothing like it")
    try await until(model) { $0.landing?.models?.sheet.nothing == "No models match" }
  }

  @Test func aSessionBegunKeepsItsCombinationAndAnotherScreenStartsOnTheAgentChosen() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    try await until(model) { $0.landing != nil }
    model.chooseModel("claude/haiku-5-5")
    try await until(model) { tiles($0)[1] == "> Haiku 5.5, Claude" }

    // Another new-session screen of the window starts on the Agent chosen, which the phone remembers.
    following.cancel()
    await following.value
    let another = NewSessionModel(core: core)
    let followingAnother = Task { await another.follow() }
    defer { followingAnother.cancel() }
    try await until(another) { $0.landing != nil }
    #expect(tiles(another)[1] == "> Haiku 5.5, Claude")

    // Nothing was begun, so it is kept among no tiles: the Server's own chosen again, it goes.
    another.chooseModel("claude/fable-5-2")
    try await until(another) { tiles($0).first == "> Fable 5.2, Claude · high · default" }
    #expect(!tiles(another).contains { $0.contains("Haiku") })

    // Begun with, it is kept, the latest first, once the Server has made the Session, and the screen after starts on
    // it too.
    another.chooseModel("claude/haiku-5-5")
    another.text = "Tidy the build"
    another.send()
    #expect(another.begun != nil)
    let next = NewSessionModel(core: core)
    let followingNext = Task { await next.follow() }
    defer { followingNext.cancel() }
    try await until(next) { $0.landing != nil }
    // The fake's Server takes a few seconds to make it.
    let kept = ["Fable 5.2, Claude · high · default", "> Haiku 5.5, Claude", "Opus 5.5, Claude · xhigh · Fast"]
    for _ in 0..<1_000 where tiles(next) != kept {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(tiles(next) == kept)
  }

  @Test func aBeginningRefusedKeepsNothingUntilItBegins() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    model.chooseModel("claude/haiku-5-5")
    // The fake's Server refuses a Prompt holding "refuse" the first time it is asked.
    model.text = "refuse this one"
    model.send()
    #expect(model.begun != nil)
    let opened = try #require(core.opened.withLock { $0.last })
    // Its bar goes once it stands refused.
    for await frame in opened.frame() where frame.bar == nil {
      break
    }
    let next = NewSessionModel(core: core)
    let followingNext = Task { await next.follow() }
    defer { followingNext.cancel() }
    try await until(next) { $0.landing != nil }
    // Chosen still, it stands as a tile; the Server's own chosen in its place says what is kept.
    next.chooseModel("claude/fable-5-2")
    try await until(next) { tiles($0).first == "> Fable 5.2, Claude · high · default" }
    #expect(!tiles(next).contains { $0.contains("Haiku") }, "nothing began, so nothing is kept")

    // Answered once the fake's Server has made it.
    try await opened.tryAgain()
    try await until(next) { tiles($0).contains("Haiku 5.5, Claude") }
  }

  @Test func theServersOwnCombinationComeBackToByAnyRoadIsHeldByItsName() throws {
    var choosing = FakeModels.Choosing(catalog: FakeModels.native, recents: [])
    choosing.chosen = try choosing.model("claude/haiku-5-5")
    #expect(choosing.chosen != nil)
    choosing.chosen = try choosing.model("claude/fable-5-2")
    #expect(choosing.chosen == choosing.own, "its row in the sheet")
    choosing.chosen = try choosing.setting("fast", to: "on")
    #expect(choosing.chosen?.model == "claude/fable-5-2")
    #expect(try choosing.setting("fast", to: "off") == choosing.own, "an option set away and back")
    #expect(try choosing.tile(choosing.own.id) == choosing.own, "its tile")
  }

  @Test func theFakeKeepsWhatTheCoreWouldOfTheCombinationsBegunWith() {
    // One whose Model cannot be chosen any more stands as no tile.
    let gone = FakeModels.Combination(model: "copilot/gemini", values: [:])
    let choosing = FakeModels.Choosing(catalog: FakeModels.native, recents: [gone] + FakeModels.recents)
    #expect(!choosing.combinations.contains(gone))
    #expect(choosing.combinations.count == 3)

    // No more are kept than the core keeps.
    let fake = FakeCore(.composing)
    for effort in 0..<12 {
      fake.beganWith(FakeModels.Combination(model: "codex/gpt", values: ["effort": "\(effort)"]))
    }
    #expect(fake.models(on: "workstation")?.recents.count == 8)
  }

  @Test func whereTheServerNamesNoAgentOrCannotSayNoSelectorStands() async throws {
    // The laptop is too old to say, and the home lab says none would serve.
    let core = FakeWindow(.several)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    for (remote, workspace, agent) in [
      ("laptop", "billing-api", nil), ("homelab", "home-assistant", "Agent unavailable"),
    ]
      as [(String, String, String?)]
    {
      try await core.chooseWorkspace(FakeWorkspace.reference(remote, workspace))
      try await until(model) { $0.landing?.workspace?.name == workspace }
      #expect(model.landing?.models == nil)
      #expect(model.landing?.agent == agent)
    }
  }

  @Test func whileTheModelLastChosenIsNotKnownToBeOfferedNothingBeginsWithAnother() async throws {
    let fake = FakeCore(.modelsLoading)
    let core = FakeWindow(over: fake)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing?.waits != nil }
    #expect(model.landing?.canSend == false)
    #expect(model.landing?.agent == nil, "not the server's own, which it would not be")
    model.text = "Tidy the build"
    model.send()
    #expect(model.begun == nil)
    #expect(throws: ActError.self) { try core.beginSession("Tidy the build", newWorktree: false) }

    fake.readModels()
    try await until(model) { $0.landing?.canSend == true }
    #expect(model.landing?.models?.tiles.first { $0.chosen }?.name == "GPT-5.2 Codex")

    // Taking the server's own is for this landing: another window goes on with what the phone remembers.
    let unread = FakeCore(.modelsUnread)
    let (first, second) = (FakeWindow(over: unread), FakeWindow(over: unread))
    let left = NewSessionModel(core: first)
    let followingLeft = Task { await left.follow() }
    defer { followingLeft.cancel() }
    try await until(left) { $0.landing?.waits?.own != nil }
    left.leaveModelToServer()
    try await until(left) { $0.landing?.canSend == true }
    #expect(throws: ActError.self) { try second.beginSession("Tidy the build", newWorktree: false) }
  }

  @Test func whereNothingCanBeginSendDoesNothing() async throws {
    let model = NewSessionModel(core: FakeWindow(.emptyServer))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    #expect(model.landing?.canSend == false)
    model.text = "Tidy the build"
    model.send()
    #expect(model.begun == nil)
    #expect(model.text == "Tidy the build", "kept as the draft")
  }

  @Test func theStackHoldsTheSessionBegunForAsLongAsItsScreenIsPushed() async throws {
    let core = FakeWindow(.composing)
    let stack = SessionStack(core: core)
    let route = LandingRoute()
    stack.path = [.landing(route)]
    let model = stack.landing(for: route)
    #expect(stack.landing(for: route) === model, "made once for its screen")
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    model.text = "Tidy the build"
    model.send()
    let begun = try #require(model.begun)
    #expect(stack.model(for: begun.route) === begun, "what it pushes reads through it")
    stack.path.append(.work(begun.route, turn: "turn-begun"))
    stack.path.removeLast()
    let session = try #require(core.opened.withLock { $0.last })
    #expect(!session.isClosed, "its screen is still pushed")
    stack.path = []
    #expect(session.isClosed, "popped to the listing, so closed")
  }

  @Test func theSessionBegunChosenInTheTreeOfOnePushedOverItIsPoppedBackTo() async throws {
    let core = FakeWindow(.composing)
    let stack = SessionStack(core: core)
    let route = LandingRoute()
    stack.path = [.landing(route)]
    let model = stack.landing(for: route)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    model.text = "Tidy the build"
    model.send()
    let begun = try #require(model.begun)
    let subagent = SessionRoute(session: "\(begun.session).1")
    stack.path.append(.session(subagent))

    stack.show(begun.session, over: subagent)
    #expect(stack.path == [.landing(route)], "it stands on the path as the screen it was begun from")
  }

  @Test func aRefusedBeginningLeftIsTheLandingsDraftAgain() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    model.text = "Refuse this one"
    model.send()
    let begun = try #require(model.begun)
    let frames = Task { await begun.follow() }
    defer { frames.cancel() }
    for _ in 0..<400 where begun.frame?.composer?.canSend != true {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(begun.frame?.bar == nil, "refused")
    begun.close()
    #expect(core.draft(for: FakeOpenedSession.landingDraft).text == "Refuse this one")
  }

  @Test func aNewWorktreeChosenIsMadeBeforeTheSessionStarts() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing?.worktree != nil }
    #expect(model.landing?.worktree?.main == "On main")
    #expect(model.landing?.worktree?.new == "In a new worktree")
    #expect(!model.newWorktree, "the main Worktree as the screen opens")
    model.newWorktree = true
    model.text = "Trim the quiet zone"
    model.send()
    let begun = try #require(model.begun)
    let frames = Task { await begun.follow() }
    defer { frames.cancel() }
    for _ in 0..<200 where begun.frame == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(begun.frame?.bar?.words == "Creating worktree")
  }

  @Test func turningToAnotherWorkspaceStartsTheWorktreeChoiceOnTheMainOneAgain() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing?.worktree != nil }
    model.newWorktree = true
    let picker = model.picker()
    #expect(
      await picker.choose(
        WorkspaceRow(
          workspace: "workspace/workstation/dotfiles", glyph: nil, name: "dotfiles", description: nil, chosen: false,
          unavailable: nil)))
    try await until(model) { $0.landing?.workspace?.name == "dotfiles" }
    #expect(!model.newWorktree)
  }

  @Test func aBareRepositoryOffersNoWorktreeAndNoSend() async throws {
    let core = FakeWindow(.composing)
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.landing != nil }
    try await core.chooseWorkspace("workspace/workstation/mirror.git")
    try await until(model) { $0.landing?.workingCopy != nil }
    #expect(model.landing?.worktree == nil)
    #expect(model.landing?.canSend == false)
    model.text = "Mirror the tags"
    model.send()
    #expect(model.begun == nil)
  }
}

@Suite @MainActor struct WorkspacePickerModelTests {
  private func until(_ model: WorkspacePickerModel, _ shown: @MainActor (WorkspacePickerModel) -> Bool) async throws {
    for _ in 0..<200 where !shown(model) {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(shown(model))
  }

  private func row(_ model: WorkspacePickerModel, _ workspace: String) throws -> WorkspaceRow {
    try #require(model.picker?.sections.flatMap(\.rows).first { $0.workspace == workspace })
  }

  @Test func everyRemotesWorkspacesStandUnderItsHeaderAndChoosingOneTicksIt() async throws {
    let core = FakeWindow(.several)
    let model = WorkspacePickerModel(core: core)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.picker != nil }
    #expect(model.picker?.title == "Begin in")
    #expect(model.picker?.sections.map(\.header) == ["workstation", "laptop", "homelab"])
    let billing = try row(model, "workspace/laptop/billing-api")
    #expect(!billing.chosen)
    #expect(await model.choose(billing))
    try await until(model) { (try? self.row($0, "workspace/laptop/billing-api"))?.chosen == true }
    var origins = core.landingOrigin().makeAsyncIterator()
    let origin = await origins.next()
    guard case .remote(let name, let beginsIn) = origin else {
      Issue.record("the Landing stands nowhere")
      return
    }
    #expect(name == "laptop")
    #expect(beginsIn.place == "laptop · billing-api")
  }

  @Test func aWorkspaceItsServerCannotReadIsNotChosen() async throws {
    let model = WorkspacePickerModel(core: FakeWindow(.paired))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.picker != nil }
    let archive = try row(model, "workspace/workstation/photo-archive")
    #expect(archive.unavailable == "Unavailable: its directory is gone")
    #expect(await model.choose(archive) == false)
    #expect(model.banner == nil)
  }

  @Test func aSearchIsHandedToTheCoreWhichSaysWhereItFindsNothing() async throws {
    let model = WorkspacePickerModel(core: FakeWindow(.several))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.picker != nil }
    model.search("relay")
    try await until(model) { $0.picker?.sections.count == 1 }
    #expect(model.picker?.sections.first?.rows.map(\.name) == ["relay-infra"])
    model.search("kernel")
    try await until(model) { $0.picker?.empty != nil }
    #expect(model.picker?.empty == "No workspaces found")
  }

  @Test func aSearchSaysWhichRemotesHaveYetToListTheirsAndNeverThatItFoundNothing() async throws {
    let model = WorkspacePickerModel(core: FakeWindow(.reaching))
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until(model) { $0.picker != nil }
    model.search("kernel")
    try await until(model) { $0.picker?.sections.count == 1 }
    #expect(model.picker?.empty == nil, "the home lab may yet list one")
    #expect(model.picker?.sections.first?.header == "homelab")
    #expect(model.picker?.sections.first?.line == "Loading workspaces…")
  }

}

/// Choosing the Remote a Session begins on, by the menu on the Landing.
@Suite @MainActor struct LandingRemoteTests {
  private func following(_ core: FakeWindow) async throws -> (NewSessionModel, Task<Void, Never>) {
    let model = NewSessionModel(core: core)
    let following = Task { await model.follow() }
    try await until { model.landing != nil }
    return (model, following)
  }

  private func until(_ done: @MainActor () -> Bool) async throws {
    for _ in 0..<300 where !done() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(done())
  }

  private func rows(_ landing: Landing?) -> [String] {
    (landing?.remotes?.remotes ?? []).map { row in
      (row.chosen ? "> " : "") + ([row.name, row.tag].compactMap(\.self)).joined(separator: ", ")
    }
  }

  @Test func theRemotesAreOfferedInTheServersOrderTheOneStoodOnTickedEachWithWhatItMeets() async throws {
    let (model, following) = try await following(FakeWindow(.unreachable))
    defer { following.cancel() }
    let remotes = try #require(model.landing?.remotes)
    #expect(remotes.words == "On workstation")
    #expect(remotes.label == "Begin on" && remotes.value == "workstation", "as it is spoken")
    #expect(rows(model.landing) == ["> workstation", "laptop", "homelab, Unreachable"])
    #expect(model.landing?.place == "shaman", "the server is named once")
  }

  @Test func withOneRemoteNothingIsOfferedAndNoServerNamed() async throws {
    let (model, following) = try await following(FakeWindow(.paired))
    defer { following.cancel() }
    #expect(model.landing?.remotes == nil)
    #expect(model.landing?.place == "shaman")
  }

  @Test func anUnreachableRemoteMayBeChosenAndAWorkspaceIsFoundOnceItAnswers() async throws {
    let core = FakeWindow(.unreachable)
    let (model, following) = try await following(core)
    defer { following.cancel() }
    model.text = "Tidy the build"
    model.newWorktree = true
    await model.chooseRemote(FakeCore.fingerprint(of: "homelab"))
    try await until { model.landing?.remotes?.words == "On homelab" }
    #expect(model.landing?.unreachable == "homelab is unreachable. Nothing begins there until it answers.")
    #expect(model.landing?.canSend == false)
    #expect(model.text == "Tidy the build", "what is written stays")
    #expect(!model.newWorktree, "on the main worktree again")
    try await core.fake.tryAgain(FakeCore.fingerprint(of: "homelab"))
    try await until { model.landing?.workspace?.name == "home-assistant" }
    #expect(model.landing?.canSend == true)
  }

  @Test func aRemoteTooOldIsAskedAgainAndRefusedNamingTheSideToUpdateTheLandingWhereItStood() async throws {
    let (model, following) = try await following(FakeWindow(.oneTooOld))
    defer { following.cancel() }
    #expect(rows(model.landing) == ["> workstation", "laptop", "homelab, Update Shaman there"])
    let choosing = Task { await model.chooseRemote(FakeCore.fingerprint(of: "homelab")) }
    try await until { model.landing?.remotes?.asking == "Asking homelab…" }
    #expect(model.landing?.remotes?.words == "On workstation", "where a session begun meanwhile begins")
    #expect(model.landing?.canSend == true)
    await choosing.value
    #expect(
      model.banner
        == "homelab runs a Shaman too old to work with this app: update Shaman there, and the pairing works again")
    try await until { model.landing?.remotes?.asking == nil }
    #expect(model.landing?.remotes?.words == "On workstation")
  }

  @Test func aRemoteTooOldAndUpdatedSinceAnswersAsItIsChosenAndTheLandingMovesThere() async throws {
    let (model, following) = try await following(FakeWindow(.updatedSince))
    defer { following.cancel() }
    #expect(rows(model.landing) == ["> workstation", "laptop", "homelab, Update Shaman there"])
    await model.chooseRemote(FakeCore.fingerprint(of: "homelab"))
    try await until { model.landing?.workspace?.name == "home-assistant" }
    #expect(rows(model.landing) == ["workstation", "laptop", "> homelab"])
    #expect(model.banner == nil)
    #expect(model.landing?.canSend == true)
  }

  @Test func theServersOwnAgentOnceChosenIsHeldByItsNameAndWaitedForAsAnyOther() async throws {
    let core = FakeWindow(.modelsLoading)
    core.fake.readModels()
    let (model, following) = try await following(core)
    defer { following.cancel() }
    let own = try #require(model.landing?.models?.tiles.first)
    model.chooseTile(own.id)
    try await until { model.landing?.models?.tiles.first?.chosen == true }
    #expect(core.fake.chosenModel()?.model == "claude/fable-5-2")
  }

  @Test func theAgentChosenStandsOnTheNextScreenAndInTheNextWindow() async throws {
    let core = FakeWindow(.composing)
    let (model, first) = try await following(core)
    defer { first.cancel() }
    model.chooseModel("claude/haiku-5-5")
    for window in [core, try #require(core.fake.window() as? FakeWindow)] {
      let (next, task) = try await following(window)
      defer { task.cancel() }
      #expect(next.landing?.models?.tiles.first(where: \.chosen)?.name == "Haiku 5.5")
    }
  }
}

@Suite struct KeptSceneTests {
  @Test func whatTheSceneKeepsCrossesItsPlainStringWhole() {
    let kept = KeptScene(
      scope: "workspace/workstation-key/dotfiles",
      pushed: [.session("workstation-key/12"), .session("workstation-key/12.1")]
    )
    #expect(KeptScene(stored: kept.stored) == kept)
    #expect(KeptScene(stored: KeptScene(pushed: [.landing]).stored).pushed == [.landing])
    let stood = KeptScene(landing: "laptop-key/billing-api", scope: "all-workspaces")
    #expect(KeptScene(stored: stood.stored) == stood, "where the Landing stood beside the scope")
  }

  @Test func whatWasKeptOfNoLandingIsReadWithNone() {
    let kept = KeptScene(stored: #"{"scope":"remote/laptop-key","pushed":[]}"#)
    #expect(kept == KeptScene(scope: "remote/laptop-key"))
  }

  @Test func aNewSceneOrOneKeptByAnotherBuildKeepsNothing() {
    for stored in ["", "not json", "{\"pushed\": 3}"] {
      #expect(KeptScene(stored: stored) == KeptScene(), "\(stored)")
    }
  }
}

@Suite @MainActor struct RestoredStackTests {
  /// Waits until `shown` holds, for as long as a moment.
  private func until(_ shown: @MainActor () -> Bool) async throws {
    for _ in 0..<300 where !shown() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(shown())
  }

  @Test func theSceneKeepsEachSessionPushedAndTheNewSessionScreenButNoTurnsWorkOrActivity() {
    let core = FakeWindow(.paired)
    let parent = SessionRoute(session: "workstation-key/12")
    let explorer = SessionRoute(session: "workstation-key/12.1")
    let stack = SessionStack(core: core)
    #expect(stack.kept.isEmpty)
    stack.path = [
      .session(parent), .work(parent, turn: "work"), .session(explorer), .work(explorer, turn: "work"),
      .detail(explorer, activity: "check"),
    ]
    #expect(stack.kept == [.session("workstation-key/12"), .session("workstation-key/12.1")])
    stack.path = [.landing(LandingRoute())]
    #expect(stack.kept == [.landing])
  }

  @Test func aStackKeptIsPushedAgainEachScreenReadAfresh() {
    let core = FakeWindow(.paired)
    let stack = SessionStack(
      core: core, restoring: [.session("workstation-key/12"), .session("workstation-key/12.1")])
    guard case .session(let parent) = stack.path.first, case .session(let explorer) = stack.path.last,
      stack.path.count == 2
    else {
      Issue.record("two Sessions' screens pushed: \(stack.path)")
      return
    }
    #expect(parent.session == "workstation-key/12")
    #expect(explorer.session == "workstation-key/12.1")
    #expect(core.opened.withLock { $0.isEmpty }, "nothing opened until its screen is drawn")
    _ = stack.model(for: explorer)
    #expect(core.opened.withLock { $0.count } == 1)
    #expect(stack.kept == [.session("workstation-key/12"), .session("workstation-key/12.1")])

    let landing = SessionStack(core: core, restoring: [.landing])
    guard case .landing = landing.path.first, landing.path.count == 1 else {
      Issue.record("the new-session screen pushed: \(landing.path)")
      return
    }
  }

  @Test func aSessionKeptThatIsGoneSendsTheReaderBackToTheListing() async throws {
    // The `several` phone's home lab is not held by the `paired` one.
    let core = FakeWindow(.paired)
    let stack = SessionStack(core: core, restoring: [.session("workstation-key/1"), .session("homelab-key/6")])
    guard case .session(let gone) = stack.path.last else {
      Issue.record("a Session pushed")
      return
    }
    let model = stack.model(for: gone)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { stack.path.isEmpty }
    #expect(core.opened.withLock { $0.allSatisfy(\.isClosed) }, "every Session closed with its screen")
  }

  @Test func aSessionKeptIsSentBackToTheListingOnlyUntilItHasBeenRead() async throws {
    let core = FakeWindow(.paired)
    let stack = SessionStack(core: core, restoring: [.session("workstation-key/7")])
    guard case .session(let route) = stack.path.first else {
      Issue.record("a Session pushed")
      return
    }
    let model = stack.model(for: route)
    #expect(model.whenGone != nil, "found gone as it is read again, it leaves nothing to return to")
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { !model.conversation.shown.isEmpty }
    // Read, it is the Session the reader is in: gone later, its screen says so, as a tapped one's does.
    try await until { model.whenGone == nil }
    #expect(stack.path.count == 1)
  }

  @Test func aSessionPushedWhileTheAppRunsThatIsGoneStaysToSaySo() async throws {
    let core = FakeWindow(.paired)
    let stack = SessionStack(core: core)
    let gone = SessionRoute(session: "homelab-key/6")
    stack.path = [.session(gone)]
    let model = stack.model(for: gone)
    let following = Task { await model.follow() }
    defer { following.cancel() }
    try await until { model.frame?.gone != nil }
    #expect(stack.path.count == 1, "its screen says it is gone")
  }

  @Test func aNewSessionScreenThatHasBegunItsSessionIsKeptAsThatSession() async throws {
    let core = FakeWindow(.composing)
    let route = LandingRoute()
    let stack = SessionStack(core: core)
    stack.path = [.landing(route)]
    let landing = stack.landing(for: route)
    let following = Task { await landing.follow() }
    defer { following.cancel() }
    try await until { landing.landing != nil }
    #expect(stack.kept == [.landing], "before its first Prompt")
    landing.text = "Map the workspace"
    landing.send()
    let begun = try #require(landing.begun)
    #expect(stack.kept == [.session(begun.session)])
  }
}

@Suite @MainActor struct RestoredListingTests {
  /// Waits until the model's listing shows what `shown` looks for.
  private func listing(of model: ListingModel, until shown: (Listing) -> Bool) async throws -> Listing {
    for _ in 0..<200 {
      if let listing = model.listing, shown(listing) { return listing }
      try await Task.sleep(for: .milliseconds(10))
    }
    Issue.record("the listing never showed what was looked for")
    return try #require(model.listing)
  }

  @Test func theScopeKeptNarrowsTheListingAgainAndMovesNoLanding() async throws {
    let core = FakeWindow(.several)
    let model = ListingModel(core: core)
    let following = Task { await model.follow(restoring: "workspace/laptop-key/billing-api") }
    defer { following.cancel() }
    let listing = try await listing(of: model) { _ in true }
    #expect(listing.title == "laptop · billing-api")
    #expect(listing.scope == "workspace/laptop-key/billing-api")
    var origins = core.landingOrigin().makeAsyncIterator()
    guard case .remote(let name, _) = await origins.next() else {
      Issue.record("the Landing stands somewhere")
      return
    }
    #expect(name == "workstation", "the Landing stays where it stood")
  }

  @Test func aScopeKeptThatIsGoneListsAllWorkspaces() async throws {
    for gone in ["remote/homelab-key", "workspace/homelab-key/home-assistant", "workspace/workstation-key/gone"] {
      let model = ListingModel(core: FakeWindow(.paired))
      let following = Task { await model.follow(restoring: gone) }
      defer { following.cancel() }
      let listing = try await listing(of: model) { _ in true }
      #expect(listing.scope == "all-workspaces", "\(gone)")
      #expect(listing.title == "All workspaces", "\(gone)")
    }
  }
}

/// A browser that records what it was asked to open and close.
@MainActor
private final class RecordingBrowser: LoginBrowser {
  private(set) var opened: [URL] = []
  private(set) var closed = 0

  func open(_ url: URL) {
    opened.append(url)
  }

  func close() {
    closed += 1
  }
}

@Suite @MainActor struct RelayLoginModelTests {
  @Test func theFirstCodeIsCopiedAndItsAddressOpenedAndBothCloseOnceTheRelayConfirms() async {
    let core = FakeWindow(.relayLogin, loginConfirmsAfter: .milliseconds(300))
    let browser = RecordingBrowser()
    var copied: [String] = []
    let model = RelayLoginModel(core: core, relay: FakeCore.relay, browser: browser) { copied.append($0) }

    let confirmed = await model.follow()

    #expect(confirmed)
    #expect(copied == ["WDJB-MJHT"])
    #expect(browser.opened == [URL(string: "https://github.com/login/device")!])
    #expect(browser.closed >= 1, "the authentication sheet is cancelled once the relay confirms")
    #expect(model.title == "Log in at relay.example.com")
    guard case .done = model.login else {
      Issue.record("the login is done: \(String(describing: model.login))")
      return
    }
  }

  @Test func leavingTheFrontGivesTheLoginUpAndClosesTheSheet() async throws {
    let core = FakeWindow(.relayLogin, loginConfirmsAfter: .seconds(60))
    let browser = RecordingBrowser()
    let model = RelayLoginModel(core: core, relay: FakeCore.relay, browser: browser) { _ in }
    let following = Task { await model.follow() }
    while browser.opened.isEmpty {
      try await Task.sleep(for: .milliseconds(20))
    }

    core.device.leftFront()

    #expect(await following.value == false)
    #expect(browser.closed >= 1)
    guard case .failed(_, let message, _) = model.login else {
      Issue.record("the login failed: \(String(describing: model.login))")
      return
    }
    #expect(message.contains("left the screen"))
  }

  @Test func cancellingWhatFollowsTheLoginGivesItUpAndKeepsNothing() async throws {
    let core = FakeWindow(.relayLogin, loginConfirmsAfter: .seconds(60))
    let browser = RecordingBrowser()
    let model = RelayLoginModel(core: core, relay: FakeCore.relay, browser: browser) { _ in }
    let following = Task { await model.follow() }
    while browser.opened.isEmpty {
      try await Task.sleep(for: .milliseconds(20))
    }
    var servers = core.device.servers().makeAsyncIterator()
    #expect(await servers.next()?.relays.first?.state == .loggingIn)

    following.cancel()

    #expect(await following.value == false)
    #expect(browser.closed >= 1)
    var after = core.device.servers().makeAsyncIterator()
    #expect(await after.next()?.relays.isEmpty == true, "nothing is kept of a login given up")
  }

  @Test func copyingAndOpeningAgainUseTheCodeShown() async throws {
    let core = FakeWindow(.relayLogin, loginConfirmsAfter: .seconds(60))
    let browser = RecordingBrowser()
    var copied: [String] = []
    let model = RelayLoginModel(core: core, relay: FakeCore.relay, browser: browser) { copied.append($0) }
    let following = Task { await model.follow() }
    while browser.opened.isEmpty {
      try await Task.sleep(for: .milliseconds(20))
    }

    model.copyAgain()
    model.openAgain()

    #expect(copied == ["WDJB-MJHT", "WDJB-MJHT"])
    #expect(browser.opened.count == 2)
    following.cancel()
    _ = await following.value
  }
}

@Suite @MainActor struct ThisDeviceSectionTests {
  /// Waits until `done` holds.
  private func until(_ done: () -> Bool) async throws {
    for _ in 0..<300 where !done() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(done())
  }

  @Test func aNameBeingWrittenStaysAsTheCoreTellsOfSomethingElse() async throws {
    let model = DeviceModel(core: FakeWindow(.pairAgain))
    let task = Task { await model.follow() }
    defer { task.cancel() }
    try await until { model.device?.pairAgain != nil }
    #expect(model.name == model.device?.name)

    model.name = "Poc"
    await model.dismissPairAgain()
    try await until { model.device?.pairAgain == nil }
    #expect(model.name == "Poc")
  }

  @Test func aNameKeptReadsAsTheCoreKeptIt() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let core = try openLiveCore(in: try CoreDirectory.prepare(in: base))
    let model = DeviceModel(core: core.window())
    let task = Task { await model.follow() }
    defer { task.cancel() }
    try await until { model.name == "iPhone" }

    model.name = "Pocket"
    await model.rename()
    try await until { model.device?.name == "Pocket" }

    model.name = "Pocket "
    await model.rename()
    try await until { model.name == "Pocket" }

    model.name = "everywhere"
    await model.rename()
    #expect(model.name == "everywhere" && model.refusal != nil, "what was refused stays beside why")

    // As another window would.
    try await core.renameDevice("Pouch")
    try await until { model.name == "Pouch" }
    #expect(model.refusal == nil, "which was of a name no longer there")
  }

  @Test func aNameRefusedStaysWhateverTheCoreToldOfMeanwhile() async throws {
    let model = DeviceModel(core: FakeWindow(.pairAgain))
    let task = Task { await model.follow() }
    defer { task.cancel() }
    try await until { model.device?.pairAgain != nil }

    model.name = "everywhere"
    let renaming = Task { await model.rename() }
    try await until { model.renaming }
    await model.dismissPairAgain()
    try await until { model.device?.pairAgain == nil }
    #expect(model.name == "everywhere")
    await renaming.value
    #expect(model.name == "everywhere" && model.refusal != nil)
  }

  @Test func aNameWrittenAfterOneWasKeptStaysAsTheCoreTellsOfSomethingElse() async throws {
    let model = DeviceModel(core: FakeWindow(.pairAgain))
    let task = Task { await model.follow() }
    defer { task.cancel() }
    try await until { model.device?.pairAgain != nil }

    model.name = " Pouch"
    await model.rename()
    #expect(model.name == "Pouch", "as the core kept it, once it has")
    model.name = "Poc"
    await model.dismissPairAgain()
    try await until { model.device?.pairAgain == nil }
    #expect(model.name == "Poc")
  }
}

@Suite @MainActor struct ServersSectionTests {
  /// The model of a sheet over `core`, following its Remotes, once it holds them.
  private func following(_ core: FakeWindow) async throws -> (DeviceModel, Task<Void, Never>) {
    let model = DeviceModel(core: core)
    let task = Task { await model.followServers() }
    while model.servers == nil {
      try await Task.sleep(for: .milliseconds(10))
    }
    return (model, task)
  }

  private func row(_ name: String, in model: DeviceModel) throws -> ServerRow {
    try #require(model.servers?.remotes.first { $0.name == name })
  }

  /// Waits until `done` holds.
  private func until(_ done: () -> Bool) async throws {
    for _ in 0..<300 where !done() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(done())
  }

  @Test func aRefusedNameStaysBesideWhyAndAKeptOneReadsAsTheCoreHoldsIt() async throws {
    let (model, task) = try await following(FakeWindow(.several))
    defer { task.cancel() }
    let workstation = try row("workstation", in: model)
    let name = model.name(of: workstation)

    name.wrappedValue = "laptop"
    model.rename(workstation)
    try await until { model.renamingRemote == nil && model.nameRefusals[workstation.remote] != nil }
    #expect(model.nameRefusals[workstation.remote] == "This phone holds another server as laptop; choose another name")
    model.leftNaming(workstation.remote)
    #expect(name.wrappedValue == "laptop", "what was refused stays beside why")

    name.wrappedValue = "studio"
    model.rename(workstation)
    #expect(model.renamingRemote == workstation.remote, "taken at once, before the field is left")
    model.leftNaming(workstation.remote)
    try await until { model.renamingRemote == nil }
    #expect(model.nameRefusals[workstation.remote] == nil)
    try await until { model.servers?.remotes.first?.name == "studio" }
    #expect(model.name(of: try row("studio", in: model)).wrappedValue == "studio")
  }

  @Test func aNameLeftUnkeptReadsAsTheCoreHoldsItAgain() async throws {
    let (model, task) = try await following(FakeWindow(.several))
    defer { task.cancel() }
    let laptop = try row("laptop", in: model)
    let name = model.name(of: laptop)
    name.wrappedValue = "attic"
    model.leftNaming(laptop.remote)
    #expect(name.wrappedValue == "laptop")
    model.rename(laptop)
    #expect(model.renamingRemote == nil, "nothing changed, nothing asked")
  }

  @Test func aRemovalConfirmedGoesAndOneOfARemoteGoneSaysSoInTheBanner() async throws {
    let (model, task) = try await following(FakeWindow(.several))
    defer { task.cancel() }
    let workstation = try row("workstation", in: model)
    model.removingRemote = workstation
    #expect(model.removingRemoteShown.wrappedValue)

    await model.remove(workstation)
    #expect(model.removingRemote == nil && model.removingNow == nil)
    #expect(model.failure == nil)
    try await until { model.servers?.remotes.map(\.name) == ["laptop", "homelab"] }

    await model.remove(workstation)
    #expect(model.failure == "This phone is no longer paired with that server")
  }
}

@Suite struct LiveRemotesTests {
  @Test func aRemoteTheCoreDoesNotHoldIsGoneToRenameOrRemove() async throws {
    let base = try scratch()
    defer { try? FileManager.default.removeItem(at: base) }
    let core = try openLiveCore(in: try CoreDirectory.prepare(in: base))
    let gone = ActError.Gone(message: "This phone is no longer paired with that server")
    await #expect(throws: gone) { try await core.renameRemote("not-a-remote", to: "study") }
    await #expect(throws: gone) { try await core.removeRemote("not-a-remote") }
  }
}

/// A scanner that counts how often it was asked whether it may scan.
@MainActor
private final class CountedScanner {
  private(set) var asked = 0
  private let access: ScanAccess

  init(_ access: ScanAccess) {
    self.access = access
  }

  var scanner: CodeScanner {
    CodeScanner(
      access: { [self] in
        asked += 1
        return access
      },
      view: { _, _ in AnyView(EmptyView()) })
  }
}

@Suite @MainActor struct ScanOfferTests {
  @Test func theCameraIsAskedForOnlyOnceScanIsPressed() async {
    let counted = CountedScanner(.granted)
    let offer = ScanOffer()
    #expect(counted.asked == 0)
    #expect(offer.access == nil)
    #expect(await offer.scan(with: counted.scanner))
    #expect(counted.asked == 1)
    #expect(offer.access == .granted)
  }

  @Test func aRefusedCameraOpensNoScannerAndSaysSo() async {
    let counted = CountedScanner(.refused)
    let offer = ScanOffer()
    #expect(await offer.scan(with: counted.scanner) == false)
    #expect(offer.access == .refused)
    // Pressed again, as after allowing it in the Settings app, it asks again.
    #expect(await offer.scan(with: counted.scanner) == false)
    #expect(counted.asked == 2)
  }

  @Test func aPhoneWithNoCameraOpensNoScanner() async {
    let offer = ScanOffer()
    #expect(await offer.scan(with: CountedScanner(.unavailable).scanner) == false)
    #expect(offer.access == .unavailable)
  }
}

@Suite @MainActor struct ScanningModelTests {
  /// A model whose screen stands at the top of its stack, as one just pushed does.
  private func atTop() -> ScanningModel {
    let model = ScanningModel(core: FakeWindow(.fresh))
    model.stands(atTop: true)
    return model
  }

  @Test func itScansOnlyOnceItStandsAtTheTop() {
    let model = ScanningModel(core: FakeWindow(.fresh))
    #expect(model.scanning == false)
    #expect(model.heard(.read(FakeCore.invite)) == nil)
    model.stands(atTop: true)
    #expect(model.scanning)
  }

  @Test func whatIsNoInviteIsPassedOverAndTheFirstInviteStopsTheScanner() {
    let model = atTop()
    for other in ["https://example.com", "WIFI:S:home;T:WPA;P:secret;;", "shaman"] {
      #expect(model.heard(.read(other)) == nil)
      #expect(model.scanning, "it keeps scanning past \(other)")
      #expect(model.passedOver == other)
    }
    #expect(model.heard(.read(FakeCore.invite)) == FakeCore.invite)
    #expect(model.scanning == false)
    #expect(model.passedOver == nil)
    #expect(model.heard(.read("shaman-v2-fake-another")) == nil, "only the first Invite is taken")
  }

  @Test func thePassedOverNoteGoesOnceItsCodeLeavesTheFrame() {
    let model = atTop()
    #expect(model.heard(.read("https://example.com")) == nil)
    #expect(model.heard(.left("https://elsewhere.example.com")) == nil)
    #expect(model.passedOver == "https://example.com", "another code leaving leaves the note")
    #expect(model.heard(.left("https://example.com")) == nil)
    #expect(model.passedOver == nil)
  }

  @Test func aMalformedInviteIsTakenSoItsConfirmationSaysWhatIsWrong() {
    let model = atTop()
    #expect(model.heard(.read("shaman-v3-from-a-newer-shaman")) == "shaman-v3-from-a-newer-shaman")
  }

  /// A back swipe begun from the confirmation and given up shows the scanner for a moment, and takes it off screen
  /// again, while its path still ends at the confirmation: nothing it sees then is taken.
  @Test func coveredOrOffScreenItTakesNothing() {
    let model = atTop()
    #expect(model.heard(.read(FakeCore.invite)) == FakeCore.invite)
    model.stands(atTop: false)
    #expect(model.scanning == false)
    #expect(model.heard(.left(FakeCore.invite)) == nil)
    #expect(model.heard(.read("shaman-v2-fake-another")) == nil)
    model.stands(atTop: false)
    #expect(model.heard(.read("shaman-v2-fake-another")) == nil)
  }

  @Test func returnedToItPassesOverTheInviteItTookUntilThatCodeLeavesTheFrame() {
    let model = atTop()
    #expect(model.heard(.read("shaman-v2-dead")) == "shaman-v2-dead")
    model.stands(atTop: false)
    model.stands(atTop: true)
    #expect(model.scanning)
    #expect(model.heard(.read("shaman-v2-dead")) == nil, "the dead Invite still in front of the camera")
    #expect(model.scanning)
    #expect(model.passedOver == nil, "an Invite is not said to be no invite")
    #expect(model.heard(.read(FakeCore.invite)) == FakeCore.invite, "another is taken")
    model.stands(atTop: false)
    model.stands(atTop: true)
    #expect(model.heard(.left(FakeCore.invite)) == nil)
    #expect(model.heard(.read(FakeCore.invite)) == FakeCore.invite, "once it left, it is read again")
  }

  @Test func aCameraThatFailsScansNoMore() {
    let model = atTop()
    #expect(model.heard(.failed) == nil)
    #expect(model.failed)
    #expect(model.scanning == false)
    #expect(model.heard(.read(FakeCore.invite)) == nil)
  }

  @Test func itSaysWhatTheCoreWords() {
    let model = ScanningModel(core: FakeWindow(.fresh))
    #expect(model.words == FakeWindow(.fresh).device.scanWords())
    #expect(model.words.looking == "Looking for a Shaman invite")
  }
}

@Suite struct QRCodeTests {
  /// An Invite as long as the largest a Serving Server is estimated to issue: four addresses and a Relay.
  private func largestInvite() throws -> String {
    let base64URL = { (data: Data) in
      data.base64EncodedString().replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")
    }
    let payload: [String: Any] = [
      "ways": [
        ["direct": "192.168.1.20:7791"], ["direct": "100.64.0.7:7791"], ["direct": "10.0.0.12:7791"],
        ["direct": "[fd7a:115c:a1e0::7]:7791"], ["relay": "relay.example.com"],
      ],
      "server_key": base64URL(Data(repeating: 7, count: 91)),
      "token": base64URL(Data(repeating: 1, count: 32)),
      "hostname": "workstation",
    ]
    let json = try JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
    return "shaman-v2-" + base64URL(json)
  }

  /// Read back by Core Image's detector, as Vision's needs hardware the simulator lacks.
  @Test func anInviteDrawnAsAServerDrawsItReadsBackWhole() throws {
    let invite = try largestInvite()
    let image = try #require(QRCode.image(of: invite)?.cgImage)
    let detector = try #require(
      CIDetector(ofType: CIDetectorTypeQRCode, context: nil, options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]))
    let read = detector.features(in: CIImage(cgImage: image)).compactMap { ($0 as? CIQRCodeFeature)?.messageString }
    #expect(read == [invite])
  }
}

/// Two windows of the fake over one phone, which split as the core's do.
@Suite struct FakeWindowTests {
  /// Where `window`'s Landing stands now.
  private func beginsIn(_ window: FakeWindow) async -> String? {
    var origins = window.landingOrigin().makeAsyncIterator()
    guard case .remote(_, let beginsIn) = await origins.next() else { return nil }
    return beginsIn.place
  }

  /// What `window`'s listing is titled now.
  private func title(of window: FakeWindow) async -> String? {
    var listings = window.listing().makeAsyncIterator()
    return await listings.next()?.title
  }

  /// Waits until `window`'s Landing stands at `place`.
  private func stands(_ window: FakeWindow, at place: String) async {
    for await now in window.landingOrigin() {
      if case .remote(_, let beginsIn) = now, beginsIn.place == place { return }
    }
  }

  @Test func onlyAChoiceOfWhereToBeginMovesALandingAndNothingDoneInOneWindowMovesTheOthers() async throws {
    let phone = FakeCore(.several)
    let first = try #require(phone.window() as? FakeWindow)
    let second = try #require(phone.window() as? FakeWindow)
    #expect(await beginsIn(first) == "workstation · shaman", "the workspace worked in last")

    second.narrowListing(FakeScope.remote("homelab").reference)
    _ = second.openSession("homelab-key/2")
    #expect(await title(of: second) == "homelab")
    #expect(await beginsIn(second) == "workstation · shaman", "neither moves it")

    try await first.chooseWorkspace("workspace/laptop/billing-api")
    #expect(await beginsIn(first) == "laptop · billing-api")
    #expect(await beginsIn(second) == "workstation · shaman")
    #expect(await title(of: first) == "All workspaces")

    let third = try #require(phone.window() as? FakeWindow)
    #expect(await beginsIn(third) == "laptop · billing-api", "last chosen, in any window")
  }

  @Test func aRemoteChosenFindsTheRepositoryLeftThenTheLastChosenThenTheOneWorkedInLast() async throws {
    let window = FakeWindow(.several)
    try await window.chooseRemote(FakeCore.fingerprint(of: "laptop"))
    #expect(await beginsIn(window) == "laptop", "until it is found")
    #expect(throws: ActError.Invalid(message: "Finding a workspace…")) {
      try window.beginSession("Tidy the build", newWorktree: false)
    }
    await stands(window, at: "laptop · shaman")
    try await window.chooseWorkspace("workspace/laptop/billing-api")
    try await window.chooseWorkspace("workspace/workstation/dotfiles")
    try await window.chooseRemote(FakeCore.fingerprint(of: "laptop"))
    await stands(window, at: "laptop · billing-api")
    try await window.chooseRemote(FakeCore.fingerprint(of: "homelab"))
    await stands(window, at: "homelab · home-assistant")
  }

  @Test func aCloneIsFoundByTheRuleTheLastChosenOfSeveralFirstAndOneThatCannotBeReadPassedOver() {
    let left = FakeFinding(leaving: FakeWorkspace.find("workstation", "shaman"))
    #expect(left.workspace(on: "laptop", chosen: "billing-api", sessions: []) == "shaman")
    #expect(FakeFinding().workspace(on: "laptop", chosen: "billing-api", sessions: []) == "billing-api")
    #expect(FakeFinding().workspace(on: "workstation", chosen: "photo-archive", sessions: []) == nil)
  }

  @Test func aLandingLeavesARemoteTooOldForTheOneChosenBeforeAndStaysWhereThereIsNone() async throws {
    let phone = FakeCore(.turnsTooOld)
    let window = try #require(phone.window() as? FakeWindow)
    let other = try #require(phone.window() as? FakeWindow)
    try await other.chooseWorkspace("workspace/homelab/relay-infra")
    try await window.chooseWorkspace("workspace/laptop/billing-api")
    try await window.chooseWorkspace("workspace/workstation/dotfiles")

    phone.turnsTooOld("workstation")
    #expect(await beginsIn(window) == "laptop · billing-api")
    #expect(
      await said(in: window)
        == "workstation runs a Shaman too old to work with this app: update Shaman there. New sessions begin in "
        + "laptop · billing-api")
    #expect(await beginsIn(other) == "homelab · relay-infra")
    #expect(await said(in: other) == nil, "no move of its own")
    let next = try #require(phone.window() as? FakeWindow)
    #expect(await beginsIn(next) == "laptop · billing-api")
    #expect(await said(in: next)?.hasPrefix("workstation runs a Shaman too old") == true, "it is the one remembered")

    phone.turnsTooOld("laptop")
    #expect(await beginsIn(window) == "homelab · relay-infra")
    phone.turnsTooOld("homelab")
    #expect(await beginsIn(window) == "homelab · relay-infra", "nowhere is better")
  }

  /// What the core says of its own accord in `window` now.
  private func said(in window: FakeWindow) async -> String? {
    for await notice in window.notices() {
      return notice?.words
    }
    return nil
  }

  @Test func whatIsFoundLateMovesNoLaterChoice() async throws {
    let window = FakeWindow(.several)
    try await window.chooseRemote(FakeCore.fingerprint(of: "homelab"))
    try await window.chooseWorkspace("workspace/laptop/billing-api")
    try await Task.sleep(for: .milliseconds(400))
    #expect(await beginsIn(window) == "laptop · billing-api")
  }

  @Test func aWindowIsHandedBackWhereItsLandingStoodAndOneWhoseRemoteIsGoneFallsToTheLastChosenHeld() async throws {
    let phone = FakeCore(.several)
    let first = try #require(phone.window() as? FakeWindow)
    try await first.chooseWorkspace("workspace/laptop/billing-api")
    let kept = try #require(first.keptLanding())

    let relaunched = try #require(FakeCore(.several).window(kept: kept) as? FakeWindow)
    #expect(await beginsIn(relaunched) == "laptop · billing-api")
    let beside = try #require(relaunched.fake.window() as? FakeWindow)
    #expect(await beginsIn(beside) == "workstation · shaman", "handed back is no choice")

    let elsewhere = try #require(FakeCore(.paired).window(kept: kept) as? FakeWindow)
    #expect(await beginsIn(elsewhere) == "workstation · shaman", "the laptop is not held there")
  }

  @Test func aRemovalIsSaidOnlyInTheWindowWhoseLandingStoodThere() async throws {
    let phone = FakeCore(.several)
    let first = try #require(phone.window() as? FakeWindow)
    let second = try #require(phone.window() as? FakeWindow)
    try await second.chooseWorkspace("workspace/laptop/billing-api")
    try await phone.removeRemote(FakeCore.fingerprint(of: "laptop"))
    #expect(await beginsIn(second) == "workstation · shaman", "the Remote chosen before it")
    var there = second.notices().makeAsyncIterator()
    #expect(await there.next()??.words == "laptop was removed. New sessions begin in workstation · shaman")
    var elsewhere = first.notices().makeAsyncIterator()
    #expect(await elsewhere.next() == .some(nil), "a window whose Landing stood elsewhere says nothing")

    // With none chosen among those left, it stands at none, and says so.
    try await phone.removeRemote(FakeCore.fingerprint(of: "workstation"))
    #expect(first.currentRemote() == "homelab", "the only one left")
  }

  @Test func aNoticeIsEachWindowsToSay() async throws {
    let phone = FakeCore(.releases)
    let first = try #require(phone.window() as? FakeWindow)
    let second = try #require(phone.window() as? FakeWindow)
    var notices = first.notices().makeAsyncIterator()
    let said = try #require(await notices.next() ?? nil)
    first.noticeSeen(said.id)
    var after = first.notices().makeAsyncIterator()
    #expect(await after.next() == .some(nil))
    var beside = second.notices().makeAsyncIterator()
    #expect(await beside.next()??.words == said.words, "seen in one window, it stands in the other")
  }

  @Test func oneDraftIsKeptForBothWindows() async throws {
    let phone = FakeCore(.paired)
    let first = try #require(phone.window() as? FakeWindow)
    let second = try #require(phone.window() as? FakeWindow)
    first.setDraft("Tidy the build", version: 0, for: "workstation-key/1")
    second.setDraft("Map the docs", version: 0, for: "workstation-key/1")
    #expect(first.draft(for: "workstation-key/1").text == "Map the docs", "whichever was written last")
  }
}

/// Two windows' composers over one fake phone, whose drafts are the device's: each field holds its own text while it
/// stands and never takes the other window's typing; what is kept is whichever was written last, which a field opening
/// later starts from; and a Prompt the core gives back lands in every field of that Session, ahead of its own text.
@Suite @MainActor struct TwoWindowsDraftTests {
  private let working = "workstation-key/1"

  private func until(_ done: @MainActor () -> Bool) async throws {
    for _ in 0..<300 where !done() {
      try await Task.sleep(for: .milliseconds(10))
    }
    #expect(done())
  }

  /// Two windows over one fake phone.
  private func windows(_ scenario: FakeCore.Scenario) throws -> (FakeWindow, FakeWindow) {
    let phone = FakeCore(scenario)
    return (try #require(phone.window() as? FakeWindow), try #require(phone.window() as? FakeWindow))
  }

  @Test func aSessionsFieldNeverTakesTheOtherWindowsTypingAndBothTakeAPromptGivenBack() async throws {
    let (first, second) = try windows(.paired)
    let here = SessionModel(core: first, session: working)
    let there = SessionModel(core: second, session: working)
    var following = Task { await here.follow() }
    let followingThere = Task { await there.follow() }
    defer { followingThere.cancel() }
    here.text = "Tidy the build"
    there.text = "Map the docs"
    #expect(here.text == "Tidy the build")
    #expect(first.draft(for: working).text == "Map the docs", "what is kept is whichever was written last")

    // Shown again, as Back from a Turn's work shows it, the field keeps its own.
    following.cancel()
    await following.value
    there.text = "Map the docs again"
    following = Task { await here.follow() }
    defer { following.cancel() }
    try await Task.sleep(for: .milliseconds(100))
    #expect(here.text == "Tidy the build")

    // Stopping gives nothing back here, and takes nothing of the other's.
    await here.stop()
    #expect(here.text == "Tidy the build")

    // A Prompt the core gives back lands ahead of each field's own text.
    FakeCore.giveBack("One more thing", in: first, to: working)
    try await until { here.text == "One more thing\nTidy the build" }
    try await until { there.text == "One more thing\nMap the docs again" }

    // A field opening later starts from whichever was written last.
    let later = SessionModel(core: try #require(first.fake.window() as? FakeWindow), session: working)
    #expect(later.text == second.draft(for: working).text)
  }

  @Test func aNewSessionFieldNeverTakesTheOtherWindowsTypingButTakesItsOwnWindowsOtherScreens() async throws {
    let (first, second) = try windows(.composing)
    let draft = FakeOpenedSession.landingDraft
    let here = NewSessionModel(core: first)
    let there = NewSessionModel(core: second)
    var following = Task { await here.follow() }
    let followingThere = Task { await there.follow() }
    defer { followingThere.cancel() }
    try await until { here.landing != nil && there.landing != nil }
    here.text = "Tidy the build"
    there.text = "Map the docs"

    // Shown again, it keeps its own against the other window's typing.
    following.cancel()
    await following.value
    following = Task { await here.follow() }
    try await Task.sleep(for: .milliseconds(100))
    #expect(here.text == "Tidy the build")

    // But it takes what another screen of its own window wrote meanwhile.
    following.cancel()
    await following.value
    first.setDraft("Tidy the build, finished", version: first.draft(for: draft).version, for: draft)
    following = Task { await here.follow() }
    defer { following.cancel() }
    try await until { here.text == "Tidy the build, finished" }
    #expect(there.text == "Map the docs")
  }

  @Test func aQuestionnaireSheetOpeningLaterStartsFromWhateverWasHalfGivenLastAndEachHoldsItsOwn() async throws {
    let (first, second) = try windows(.paired)
    let waiting = "workstation-key/13"
    let here = SessionModel(core: first, session: waiting)
    let following = Task { await here.follow() }
    defer { following.cancel() }
    try await until { here.presented != nil }
    guard case .questionnaire(let questionnaire) = try #require(here.presented).intervention else {
      Issue.record("no Questionnaire is presented")
      return
    }
    let machine = questionnaire.questions[0]
    here.changeDraft(of: questionnaire) { $0.write("after lunch", of: machine) }

    // A sheet opening later in the other window starts from it.
    let there = SessionModel(core: second, session: waiting)
    #expect(there.draft(of: questionnaire).written == "after lunch")

    // One standing untouched, its sheet drawn again, keeps what it first read.
    let untouched = SessionModel(core: try #require(first.fake.window() as? FakeWindow), session: waiting)
    #expect(untouched.draft(of: questionnaire).written == "after lunch")
    there.changeDraft(of: questionnaire) { $0.write("after tea", of: machine) }
    #expect(untouched.draft(of: questionnaire).written == "after lunch", "drawn again, it takes nothing of the other's")

    // Each sheet holds its own while it stands; one opening later starts from the last written.
    #expect(here.draft(of: questionnaire).written == "after lunch")
    let later = SessionModel(core: try #require(first.fake.window() as? FakeWindow), session: waiting)
    #expect(later.draft(of: questionnaire).written == "after tea")
  }
}

/// A window's root, which asks the device for its window once, as it is drawn.
@Suite @MainActor struct LaunchArgumentsTests {
  @Test func whatALaunchAsksIsShownInTheFirstWindowDrawnAlone() {
    let phone = FakeCore(.paired)
    let launch = LaunchArguments(
      invite: "shaman-v2-fake-workstation", opening: "workstation-key/1", composing: true, aside: .tree)
    // SwiftUI may make a root and let it go before it is drawn: made first, it claims nothing.
    let neverDrawn = HeldWindow(over: phone, launch: launch)
    let first = HeldWindow(over: phone, launch: launch)
    let second = HeldWindow(over: phone, launch: launch)

    #expect(
      first.launched
        == LaunchArguments.Asked(
          invite: "shaman-v2-fake-workstation", opening: "workstation-key/1", composing: true, aside: .tree))
    #expect(first.launched.opening == "workstation-key/1", "claimed once, and kept by the window that claimed it")
    #expect(second.launched == LaunchArguments.Asked(), "a window drawn after shows nothing of it")
    #expect(neverDrawn.launched == LaunchArguments.Asked())
  }
}

@Suite @MainActor struct WindowRootTests {
  @Test func aWindowsRootMadeAgainAndAgainAsksTheDeviceForNoWindowUntilItIsDrawn() {
    let phone = FakeCore(.paired)
    for _ in 0..<3 {
      _ = RootScreen(core: phone, appVersion: "0.1.0 (1)")
    }
    #expect(
      phone.windowCount == 0, "SwiftUI lets go of all but the first, which is asked for its window as it is drawn")
  }
}
