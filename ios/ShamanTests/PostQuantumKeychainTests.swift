import Foundation
import Security
import ShamanCore
import ShamanUI
import Synchronization
import Testing

/// Hosted Keychain tests for post-quantum iPhone Secure Enclave identities (`ShamanTests`).
/// Runs inside the signed host app so real iOS Keychain items and accessibility attributes are exercised.
@Suite struct PostQuantumKeychainTests {
  private final class MlDsa65OnlyBridge: PhoneEnclaveBridge {
    private let inner = ApplePhoneEnclaveBridge()

    func isAvailable() -> Bool { inner.isAvailable() }

    func supportsAlgorithm(algorithm: PhoneKeyAlgorithm) -> Bool {
      algorithm == .mlDsa65 && inner.supportsAlgorithm(algorithm: .mlDsa65)
    }

    func createKey(algorithm: PhoneKeyAlgorithm) throws -> PhoneCreatedKey {
      try inner.createKey(algorithm: algorithm)
    }

    func openKey(algorithm: PhoneKeyAlgorithm, rawBlob: Data) throws -> PhoneEnclaveKey {
      try inner.openKey(algorithm: algorithm, rawBlob: rawBlob)
    }
  }

  private func scratchDirectory() throws -> URL {
    let dir = FileManager.default.temporaryDirectory.appending(
      path: "pq-keychain-\(UUID().uuidString)", directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    return dir
  }

  @Test func mlDsa87PersistsInRealKeychainWithDeviceOnlyAccessibilityAndSurvivesRestart() throws {
    let dir = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dir) }
    let prefix = "test-pq87-\(UUID().uuidString)-"
    let store = KeychainPhoneBlobStore(accountPrefix: prefix)
    var accountsToClean: [String] = []
    defer {
      for account in accountsToClean { try? store.deleteBlob(itemAccount: account) }
    }

    let custody = PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false),
      bridge: ApplePhoneEnclaveBridge(),
      store: store
    )
    let created = try custody.loadOrCreate()
    accountsToClean.append(created.keychainAccount())
    #expect(created.algorithm() == .mlDsa87)

    // Verify Keychain item attributes directly via Security framework.
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: store.service,
      kSecAttrAccount as String: store.fullAccount(for: created.keychainAccount()),
      kSecReturnAttributes as String: true,
    ]
    var found: CFTypeRef?
    #expect(SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess)
    let attributes = try #require(found as? [String: Any])
    #expect(
      attributes[kSecAttrAccessible as String] as? String
        == kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly as String)
    #expect((attributes[kSecAttrSynchronizable as String] as? Bool ?? false) == false)

    // Simulated restart: fresh custody instance reloads from Keychain + disk and signs.
    let restarted = PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false),
      bridge: ApplePhoneEnclaveBridge(),
      store: store
    )
    let loaded = try restarted.loadExisting()
    #expect(loaded.fingerprint() == created.fingerprint())
    let message = Data("keychain-hosted-mldsa87".utf8)
    let signature = try loaded.sign(message: message)
    #expect(signature.count == 4627)
    #expect(loaded.verify(message: message, signature: signature))

    // Explicit replacement writes new Keychain item, removes old item, and persists across restart.
    let prepared = try restarted.prepareReplacement()
    accountsToClean.append(prepared.keychainAccount())
    let committed = try restarted.commitReplacement(prepared: prepared)
    #expect(committed.fingerprint() != created.fingerprint())
    #expect(try store.readBlob(itemAccount: created.keychainAccount()) == nil)
    #expect(try store.readBlob(itemAccount: committed.keychainAccount()) != nil)

    let afterReplace = try PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false),
      bridge: ApplePhoneEnclaveBridge(),
      store: store
    ).loadExisting()
    #expect(afterReplace.fingerprint() == committed.fingerprint())
  }

  @Test func mlDsa65PersistsInRealKeychainAndSignsVerifiably() throws {
    let dir = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dir) }
    let prefix = "test-pq65-\(UUID().uuidString)-"
    let store = KeychainPhoneBlobStore(accountPrefix: prefix)
    var accountsToClean: [String] = []
    defer {
      for account in accountsToClean { try? store.deleteBlob(itemAccount: account) }
    }

    let bridge = MlDsa65OnlyBridge()
    let custody = PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false),
      bridge: bridge,
      store: store
    )
    let created = try custody.loadOrCreate()
    accountsToClean.append(created.keychainAccount())
    #expect(created.algorithm() == .mlDsa65)

    let loaded = try PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false),
      bridge: bridge,
      store: store
    ).loadExisting()
    #expect(loaded.fingerprint() == created.fingerprint())
    let message = Data("keychain-hosted-mldsa65".utf8)
    let signature = try loaded.sign(message: message)
    #expect(signature.count == 3309)
    #expect(loaded.verify(message: message, signature: signature))
  }

  /// Exercises the real `ThinClient` / `LiveCore` pairing & invite path on the iOS simulator
  /// with BOTH ML-DSA-87 and ML-DSA-65 backed by the real Keychain (`KeychainPhoneBlobStore`)
  /// and verifies persistence across a core restart (#1147, #1129).
  @Test func liveCoreExercisesInviteReadingAndKeychainPersistenceForBothMlDsa87And65() async throws {
    let syntheticInvite =
      "shaman-v2-TTLFK3N4MCTRBU3YUMAR2AOX5UKXS4CXIK6ODXE5VKWHTX7AA2YFUBFPWBZ5DMKU6RDSP4WOZJ3NOTTH5MMUBOVQTXMVBCAG52SGJGAEMRSXG2YBA3AKQAIUDZQQ"

    let cases: [(String, any PhoneEnclaveBridge, String)] = [
      ("87", ApplePhoneEnclaveBridge(), "In the Secure Enclave (ML-DSA-87)"),
      ("65", MlDsa65OnlyBridge(), "In the Secure Enclave (ML-DSA-65)"),
    ]

    for (label, bridge, expectedStatus) in cases {
      let dir = try scratchDirectory()
      defer { try? FileManager.default.removeItem(at: dir) }
      let prefix = "test-livecore-\(label)-\(UUID().uuidString)-"
      let store = KeychainPhoneBlobStore(accountPrefix: prefix)

      let custody = PhoneIdentityCustody(
        directory: dir.path(percentEncoded: false),
        bridge: bridge,
        store: store
      )
      let created = try custody.loadOrCreate()
      defer { try? store.deleteBlob(itemAccount: created.keychainAccount()) }

      let core = try LiveCore(
        directory: dir,
        enclave: bridge,
        store: store,
        legacyKeychainAccount: nil
      )
      #expect(core.isInvite(syntheticInvite))
      guard case .readable(let read) = core.readInvite(syntheticInvite) else {
        Issue.record("expected synthetic v2 invite to read cleanly for ML-DSA-\(label)")
        continue
      }
      #expect(read.hostname == "desk")
      #expect(read.fingerprint.count == 64)

      var deviceIterator = core.thisDevice().makeAsyncIterator()
      let device = try #require(await deviceIterator.next())
      #expect(device.fingerprint == created.fingerprint())
      #expect(device.identityStatus == expectedStatus)

      // Reopen a fresh LiveCore over the same directory & Keychain store to prove persistence.
      let reopened = try LiveCore(
        directory: dir,
        enclave: bridge,
        store: store,
        legacyKeychainAccount: nil
      )
      var reopenedIterator = reopened.thisDevice().makeAsyncIterator()
      let reopenedDevice = try #require(await reopenedIterator.next())
      #expect(reopenedDevice.fingerprint == created.fingerprint())
      #expect(reopenedDevice.identityStatus == expectedStatus)
    }
  }
}
