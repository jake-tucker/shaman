import CoreImage
import Foundation
import ShamanCore
import Testing
import UIKit

@testable import ShamanUI

@Suite struct InviteV2ScanningTests {
  /// Confirmed deterministic synthetic v2 Invite fixtures (public dummy bytes, zero real secrets).
  private static let lanAndRelay =
    "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEBRC4TFNRQXSLTFPBQW24DMMUXGG33N"
  private static let lanOnly =
    "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGAEMRSXG2YBA3AKQAIUDZQQ"
  private static let multiAddress =
    "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGASN5TGM2LDMUWXO33SNNZXIYLUNFXW4AIGYCUACFA6MEAQMZDFMZTR4YIBAYFAAAAIDZQQEEX5PIIVZIPAAAAAAAAAAAJDIVTYDZQQGELSMVWGC6JOMV4GC3LQNRSS4Y3PNU"
  private static let unknownOnlyWaysV2 =
    "shaman-v2-GMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZTGMZUIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRCEIRALMZ2XI5LSMUWW63TMPEIAGAICAPEAO4LVNFRS25RS"
  private static let syntheticPinHex = "9cd6556dbc60a710d378a3011d01d7ed1579705742bce1dc9daaac79dfe006b0"

  private func withLiveCore<T>(_ body: (LiveCore) throws -> T) throws -> T {
    let base = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString, directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: base, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: base) }
    let core = try LiveCore(
      directory: try CoreDirectory.prepare(in: base),
      enclave: ApplePhoneEnclaveBridge(),
      store: MemoryPhoneBlobStore(),
      legacyKeychainAccount: nil)
    return try body(core)
  }

  /// Every synthetic v2 fixture round-trips whole through QR generation and Core Image's QR detector.
  @Test func syntheticV2FixturesRoundTripThroughCoreImageQRDetector() throws {
    let detector = try #require(
      CIDetector(ofType: CIDetectorTypeQRCode, context: nil, options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]))
    for invite in [Self.lanAndRelay, Self.lanOnly, Self.multiAddress] {
      let image = try #require(QRCode.image(of: invite)?.cgImage)
      let decoded = detector.features(in: CIImage(cgImage: image))
        .compactMap { ($0 as? CIQRCodeFeature)?.messageString }
      #expect(decoded == [invite])
    }
  }

  /// Scanning each synthetic v2 fixture stops `ScanningModel` and decodes through `LiveCore.readInvite` (the shared
  /// Rust v2 codec) with the full 64-hex pin, hostname and ways.
  @Test @MainActor func liveCoreScansAndPreviewsAllThreeSyntheticV2Fixtures() throws {
    try withLiveCore { core in
      let window = core.window()

      let cases: [(invite: String, host: String, ways: [String])] = [
        (Self.lanAndRelay, "office-workstation", ["192.168.1.20:7777", "Relay https://relay.example.com"]),
        (Self.lanOnly, "desk", ["192.168.1.20:7777"]),
        (
          Self.multiAddress, "office-workstation",
          [
            "192.168.1.20:7777", "100.101.102.103:7777", "10.0.0.8:7777", "[fd7a:115c:a1e0::1234:5678]:7777",
            "Relay https://relay.example.com",
          ]
        ),
      ]

      for testCase in cases {
        let model = ScanningModel(core: window)
        model.stands(atTop: true)
        #expect(model.heard(.read("https://example.com")) == nil)
        #expect(model.scanning)

        let scanned = model.heard(.read(testCase.invite))
        #expect(scanned == testCase.invite)
        #expect(model.scanning == false)

        let reading = core.readInvite("  \(testCase.invite)\n")
        guard case .readable(let read) = reading else {
          Issue.record("expected readable v2 invite, got \(reading)")
          continue
        }
        #expect(read.hostname == testCase.host)
        #expect(read.remoteName == testCase.host)
        #expect(read.fingerprint == Self.syntheticPinHex)
        #expect(read.fingerprint.count == 64)
        #expect(read.ways.map(\.address) == testCase.ways)
        if let relayWay = read.ways.first(where: { $0.address == "Relay https://relay.example.com" }) {
          #expect(relayWay.note == "login needed")
          #expect(relayWay.login?.relay == "https://relay.example.com")
        }
      }
    }
  }

  /// On phone, a legacy `shaman-v1-` invite asks to update Shaman on the other machine, while a future invite or
  /// unknown-only-ways v2 invite asks to update this app, and malformed / oversize inputs are never conflated.
  @Test @MainActor func liveCoreDistinguishesV1FromFutureAndMalformedInvites() throws {
    try withLiveCore { core in
      let window = core.window()
      let model = ScanningModel(core: window)
      model.stands(atTop: true)

      // v1 invite stops the scanner so confirmation tells the user to update the other machine.
      let oldV1 = "shaman-v1-eyJ3IjpbXX0"
      #expect(model.heard(.read(oldV1)) == oldV1)
      #expect(
        core.readInvite(oldV1)
          == .unreadable(message: "Update Shaman on the other machine and create a new invite."))

      // Future prefix and unknown-only-ways v2 both ask to update this app.
      let updateApp = "That invite is from a newer Shaman than this app can pair with; update the app"
      for future in ["shaman-v3-AAAA", Self.unknownOnlyWaysV2] {
        #expect(core.isInvite(future))
        #expect(core.readInvite(future) == .unreadable(message: updateApp))
      }

      // Malformed and oversize invites keep their distinct errors.
      #expect(core.readInvite("shaman-v2-INVALID!") == .unreadable(message: "Invite payload is malformed"))
      #expect(
        core.readInvite("hello")
          == .unreadable(message: "Invite must start with `shaman-`; was all of it copied?"))
      let oversize = "shaman-v2-" + String(repeating: "A", count: 40_000)
      if case .unreadable(let message) = core.readInvite(oversize) {
        #expect(message.contains("32 KiB"))
      } else {
        Issue.record("expected oversize invite to fail")
      }
    }
  }

  /// Post-cutover pairing prompt removes stale CLI `--qr` hints while keeping `/serve` QR and `shaman serve invite`.
  @Test func v2PairingPromptOmitsCliQrHint() throws {
    let live = try withLiveCore { $0.pairingPrompt() }
    let fake = FakeCore(.fresh).pairingPrompt()
    for prompt in [live, fake] {
      #expect(prompt.contains("/serve"))
      #expect(prompt.contains("shaman serve invite"))
      #expect(!prompt.contains("--qr"))
    }
  }

  /// `FakeCore.readInvite` preserves the same v1 vs future vs malformed separator/prefix distinction as `LiveCore`.
  @Test func fakeCoreReadInviteMatchesV1AndFutureGuidance() throws {
    let fake = FakeCore(.fresh)
    #expect(
      fake.readInvite("shaman-v1-fake-workstation")
        == .unreadable(message: "Update Shaman on the other machine and create a new invite."))
    #expect(
      fake.readInvite("shaman-v3-AAAA")
        == .unreadable(message: "That invite is from a newer Shaman than this app can pair with; update the app"))
    #expect(
      fake.readInvite("hello")
        == .unreadable(message: "Invite must start with `shaman-`; was all of it copied?"))
    for malformed in [
      "shaman-", "shaman-v1", "shaman--v1-x", "shaman-v2", "shaman-v3", "shaman-v0-x", "shaman-v03-x",
    ] {
      #expect(fake.readInvite(malformed) == .unreadable(message: "Invite is malformed"), "input: \(malformed)")
    }
    #expect(fake.readInvite("shaman-v2-") == .unreadable(message: "Invite payload is malformed"))
    // Verify LiveCore and FakeCore agree on every malformed edge case.
    try withLiveCore { live in
      for edge in [
        "shaman-", "shaman-v1", "shaman--v1-x", "shaman-v2", "shaman-v2-", "shaman-v3", "shaman-v0-x", "shaman-v03-x",
      ] {
        #expect(fake.readInvite(edge) == live.readInvite(edge), "mismatch on \(edge)")
      }
    }
    if case .readable(let invite) = fake.readInvite(Self.lanAndRelay) {
      #expect(invite.hostname == "workstation")
      #expect(invite.fingerprint.count == 64)
    } else {
      Issue.record("expected fake v2 invite to be readable")
    }
  }
}
