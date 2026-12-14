import CryptoKit
import Foundation
import Security
import ShamanCore
import Synchronization
import Testing

@testable import ShamanUI

/// In-memory `PhoneBlobStore` for unhosted package unit tests (no Keychain entitlement required).
final class MemoryPhoneBlobStore: PhoneBlobStore {
  let items = Mutex<[String: Data]>([:])
  let locked = Atomic<Bool>(false)

  func readBlob(itemAccount: String) throws -> Data? {
    if locked.load(ordering: .acquiring) {
      throw PhoneStoreError.Locked(message: "Keychain is locked")
    }
    return items.withLock { $0[itemAccount] }
  }

  func writeBlob(itemAccount: String, envelopeBytes: Data) throws {
    if locked.load(ordering: .acquiring) {
      throw PhoneStoreError.Locked(message: "Keychain is locked")
    }
    items.withLock { $0[itemAccount] = envelopeBytes }
  }

  func deleteBlob(itemAccount: String) throws {
    if locked.load(ordering: .acquiring) {
      throw PhoneStoreError.Locked(message: "Keychain is locked")
    }
    items.withLock { _ = $0.removeValue(forKey: itemAccount) }
  }
}

/// Spy wrapper over the real simulator `ApplePhoneEnclaveBridge` that records every `openKey` call
/// and optionally simulates unsupported algorithms or injected failures.
private final class SpyPhoneEnclaveBridge: PhoneEnclaveBridge {
  private let inner = ApplePhoneEnclaveBridge()
  let supports87 = Atomic<Bool>(true)
  let supports65 = Atomic<Bool>(true)
  let openCalls = Mutex<[(PhoneKeyAlgorithm, Data)]>([])
  let failOpen = Mutex<PhoneEnclaveError?>(nil)
  let failCreate87 = Mutex<PhoneEnclaveError?>(nil)

  var openCount: Int {
    openCalls.withLock { $0.count }
  }

  func clearSpy() {
    openCalls.withLock { $0.removeAll() }
  }

  func isAvailable() -> Bool {
    inner.isAvailable()
  }

  func supportsAlgorithm(algorithm: PhoneKeyAlgorithm) -> Bool {
    switch algorithm {
    case .mlDsa87: supports87.load(ordering: .acquiring) && inner.supportsAlgorithm(algorithm: .mlDsa87)
    case .mlDsa65: supports65.load(ordering: .acquiring) && inner.supportsAlgorithm(algorithm: .mlDsa65)
    }
  }

  func createKey(algorithm: PhoneKeyAlgorithm) throws -> PhoneCreatedKey {
    if algorithm == .mlDsa87, let err = failCreate87.withLock({ $0 }) {
      throw err
    }
    return try inner.createKey(algorithm: algorithm)
  }

  func openKey(algorithm: PhoneKeyAlgorithm, rawBlob: Data) throws -> PhoneEnclaveKey {
    openCalls.withLock { $0.append((algorithm, rawBlob)) }
    if let err = failOpen.withLock({ $0 }) {
      throw err
    }
    return try inner.openKey(algorithm: algorithm, rawBlob: rawBlob)
  }
}

private func scratchDirectory() throws -> URL {
  let dir = FileManager.default.temporaryDirectory.appending(
    path: "pq-phone-\(UUID().uuidString)", directoryHint: .isDirectory)
  try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
  return dir
}

@Suite struct PostQuantumPhoneIdentityTests {
  @Test func simulatorCreatesPersistsAndVerifiesBothMlDsa87AndMlDsa65() throws {
    // 1. Default simulator selection picks Secure Enclave ML-DSA-87.
    let dir87 = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dir87) }
    let bridge87 = SpyPhoneEnclaveBridge()
    let store87 = MemoryPhoneBlobStore()
    let custody87 = PhoneIdentityCustody(
      directory: dir87.path(percentEncoded: false), bridge: bridge87, store: store87)

    let created87 = try custody87.loadOrCreate()
    #expect(created87.algorithm() == .mlDsa87)
    #expect(created87.storageSummary() == "In the Secure Enclave (ML-DSA-87)")
    #expect(created87.fingerprint().count == 64)

    let message = Data("ios-simulator-mldsa-test".utf8)
    let sig87 = try created87.sign(message: message)
    #expect(sig87.count == 4627)
    #expect(created87.verify(message: message, signature: sig87))
    #expect(!created87.verify(message: Data("other".utf8), signature: sig87))

    // Simulated restart: fresh PhoneIdentityCustody over the same directory & store.
    let restarted87 = PhoneIdentityCustody(
      directory: dir87.path(percentEncoded: false), bridge: bridge87, store: store87)
    let loaded87 = try restarted87.loadExisting()
    #expect(loaded87.fingerprint() == created87.fingerprint())
    #expect(loaded87.algorithm() == .mlDsa87)
    let sig87Again = try loaded87.sign(message: message)
    #expect(loaded87.verify(message: message, signature: sig87Again))

    // 2. Confirmed lack of support for 87 descends automatically to Secure Enclave ML-DSA-65.
    let dir65 = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dir65) }
    let bridge65 = SpyPhoneEnclaveBridge()
    bridge65.supports87.store(false, ordering: .releasing)
    let store65 = MemoryPhoneBlobStore()
    let custody65 = PhoneIdentityCustody(
      directory: dir65.path(percentEncoded: false), bridge: bridge65, store: store65)

    let created65 = try custody65.loadOrCreate()
    #expect(created65.algorithm() == .mlDsa65)
    #expect(created65.storageSummary() == "In the Secure Enclave (ML-DSA-65)")
    let sig65 = try created65.sign(message: message)
    #expect(sig65.count == 3309)
    #expect(created65.verify(message: message, signature: sig65))

    let restarted65 = PhoneIdentityCustody(
      directory: dir65.path(percentEncoded: false), bridge: bridge65, store: store65)
    let loaded65 = try restarted65.loadExisting()
    #expect(loaded65.fingerprint() == created65.fingerprint())
    #expect(loaded65.algorithm() == .mlDsa65)
  }

  @Test func bridgeSpyRejectsDamagedSwappedAndRawBlobsBeforeCryptoKitInitializer() throws {
    let dir = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dir) }
    let bridge = SpyPhoneEnclaveBridge()
    let store = MemoryPhoneBlobStore()
    let custody = PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false), bridge: bridge, store: store)

    let created = try custody.loadOrCreate()
    let account = created.keychainAccount()
    let goodEnvelope = try #require(try store.readBlob(itemAccount: account))
    let recordUrl = dir.appending(path: "phone-identity.json")
    let origRecordData = try Data(contentsOf: recordUrl)

    // Create a genuine ML-DSA-65 identity in a scratch directory to obtain a valid 65 envelope.
    let scratch65 = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: scratch65) }
    let bridge65 = SpyPhoneEnclaveBridge()
    bridge65.supports87.store(false, ordering: .releasing)
    let store65 = MemoryPhoneBlobStore()
    let custody65 = PhoneIdentityCustody(
      directory: scratch65.path(percentEncoded: false), bridge: bridge65, store: store65)
    let other65 = try custody65.loadOrCreate()
    let env65 = try #require(try store65.readBlob(itemAccount: other65.keychainAccount()))
    let checksum65 = other65.envelopeChecksum()

    // Also get a raw un-enveloped CryptoKit blob directly.
    let rawKey = try ApplePhoneEnclaveBridge().createKey(algorithm: .mlDsa65)

    var damagedMagic = goodEnvelope
    damagedMagic[0] ^= 0xff
    var badChecksum = goodEnvelope
    badChecksum[14] ^= 0x01
    let truncated = goodEnvelope.dropLast(2)

    let cases: [(String, Data, String?)] = [
      ("damaged magic", damagedMagic, nil),
      ("corrupt checksum", badChecksum, nil),
      ("truncated", Data(truncated), nil),
      ("raw un-enveloped CryptoKit blob", rawKey.rawBlob, nil),
      ("swapped 65 envelope without marker checksum update", env65, nil),
      ("swapped 65 envelope with matching marker checksum (algorithm tag mismatch)", env65, checksum65),
    ]

    for (label, tampered, overrideChecksum) in cases {
      if let cs = overrideChecksum {
        var json = try #require(try JSONSerialization.jsonObject(with: origRecordData) as? [String: Any])
        json["envelope_checksum"] = cs
        try JSONSerialization.data(withJSONObject: json).write(to: recordUrl)
      } else {
        try origRecordData.write(to: recordUrl)
      }
      try store.writeBlob(itemAccount: account, envelopeBytes: tampered)
      bridge.clearSpy()

      do {
        _ = try custody.loadExisting()
        Issue.record("expected \(label) to fail")
      } catch PhoneCustodyError.PermanentLoss {
        #expect(bridge.openCount == 0, "\(label) must reject BEFORE CryptoKit openKey is called")
      } catch {
        Issue.record("\(label): unexpected error \(error)")
      }
    }

    // Same-algorithm substitution (different genuine ML-DSA-87 envelope + updated checksum) is caught by pin!
    let scratch87 = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: scratch87) }
    let storeSub = MemoryPhoneBlobStore()
    let custodySub = PhoneIdentityCustody(
      directory: scratch87.path(percentEncoded: false), bridge: SpyPhoneEnclaveBridge(), store: storeSub)
    let sub87 = try custodySub.loadOrCreate()
    let subEnv = try #require(try storeSub.readBlob(itemAccount: sub87.keychainAccount()))
    var json = try #require(try JSONSerialization.jsonObject(with: origRecordData) as? [String: Any])
    json["envelope_checksum"] = sub87.envelopeChecksum()
    try JSONSerialization.data(withJSONObject: json).write(to: recordUrl)
    try store.writeBlob(itemAccount: account, envelopeBytes: subEnv)
    do {
      _ = try custody.loadExisting()
      Issue.record("same-algorithm key substitution must fail pin verification")
    } catch PhoneCustodyError.PermanentLoss(let message) {
      #expect(message.contains("fingerprint"))
    } catch {
      Issue.record("unexpected error for same-algorithm substitution: \(error)")
    }
  }

  @Test func phoneNeverChoosesSoftwareAndPreservesDataOnRefusalUntilVerifiedCommit() throws {
    // 1. Neither 87 nor 65 supported -> stops with UnsupportedHardware (no software fallback).
    let dirNone = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dirNone) }
    let bridgeNone = SpyPhoneEnclaveBridge()
    bridgeNone.supports87.store(false, ordering: .releasing)
    bridgeNone.supports65.store(false, ordering: .releasing)
    let storeNone = MemoryPhoneBlobStore()
    let custodyNone = PhoneIdentityCustody(
      directory: dirNone.path(percentEncoded: false), bridge: bridgeNone, store: storeNone)
    #expect(throws: PhoneCustodyError.self) {
      _ = try custodyNone.loadOrCreate()
    }
    #expect(storeNone.items.withLock { $0.isEmpty })

    // 2. Lock on 87 creation stops with Blocked (never descends to 65).
    let dirLock = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dirLock) }
    let bridgeLock = SpyPhoneEnclaveBridge()
    bridgeLock.failCreate87.withLock { $0 = .AuthOrLock(message: "device locked") }
    let storeLock = MemoryPhoneBlobStore()
    let custodyLock = PhoneIdentityCustody(
      directory: dirLock.path(percentEncoded: false), bridge: bridgeLock, store: storeLock)
    do {
      _ = try custodyLock.loadOrCreate()
      Issue.record("locked creation must block")
    } catch PhoneCustodyError.Blocked {
      #expect(storeLock.items.withLock { $0.isEmpty })
    } catch {
      Issue.record("unexpected error: \(error)")
    }

    // 3. Refusal preserves remotes, relays, drafts, and device name; explicit replacement clears
    //    relationships only on verified commit while keeping device name.
    let dir = try scratchDirectory()
    defer { try? FileManager.default.removeItem(at: dir) }
    let bridge = SpyPhoneEnclaveBridge()
    let store = MemoryPhoneBlobStore()
    let custody = PhoneIdentityCustody(
      directory: dir.path(percentEncoded: false), bridge: bridge, store: store)

    let initial = try custody.loadOrCreate()
    let deviceRecordUrl = dir.appending(path: "thin-client.json")
    let remotesUrl = dir.appending(path: "remotes.json")
    let relaysUrl = dir.appending(path: "relays.json")
    let draftsUrl = dir.appending(path: "drafts.json")
    try Data(#"{"name":"My Phone"}"#.utf8).write(to: deviceRecordUrl)
    try Data(#"[{"name":"desk"}]"#.utf8).write(to: remotesUrl)
    try Data(#"[{"address":"https://relay.example"}]"#.utf8).write(to: relaysUrl)
    try Data(#"{"desk/1":"draft"}"#.utf8).write(to: draftsUrl)

    // Chip refusal on load preserves every file.
    bridge.failOpen.withLock { $0 = .PermanentChipRefusal(message: "CryptoTokenKit -3") }
    do {
      _ = try custody.loadExisting()
      Issue.record("chip refusal must fail")
    } catch PhoneCustodyError.PermanentLoss {
      #expect(FileManager.default.fileExists(atPath: remotesUrl.path(percentEncoded: false)))
      #expect(FileManager.default.fileExists(atPath: relaysUrl.path(percentEncoded: false)))
      #expect(FileManager.default.fileExists(atPath: draftsUrl.path(percentEncoded: false)))
    }
    bridge.failOpen.withLock { $0 = nil }

    // Prepare verified replacement -> relationships still intact until commit.
    let prepared = try custody.prepareReplacement()
    #expect(prepared.fingerprint() != initial.fingerprint())
    #expect(FileManager.default.fileExists(atPath: remotesUrl.path(percentEncoded: false)))
    #expect(FileManager.default.fileExists(atPath: draftsUrl.path(percentEncoded: false)))

    // Commit replacement -> device name kept, relationships & drafts cleared, old key removed.
    let committed = try custody.commitReplacement(prepared: prepared)
    #expect(committed.fingerprint() == prepared.fingerprint())
    #expect(!FileManager.default.fileExists(atPath: remotesUrl.path(percentEncoded: false)))
    #expect(!FileManager.default.fileExists(atPath: relaysUrl.path(percentEncoded: false)))
    #expect(!FileManager.default.fileExists(atPath: draftsUrl.path(percentEncoded: false)))
    let updatedDevice = try #require(
      try JSONSerialization.jsonObject(with: Data(contentsOf: deviceRecordUrl)) as? [String: Any])
    #expect(updatedDevice["name"] as? String == "My Phone")
    #expect(updatedDevice["pair_again"] as? Bool == true)
    #expect(try store.readBlob(itemAccount: initial.keychainAccount()) == nil)
  }

  @Test func deviceAndServerModelsExposeIdentityStatusAndAttributedClaimsOffline() async {
    let several = FakeCore(.several)
    var deviceIterator = several.thisDevice().makeAsyncIterator()
    let device = await deviceIterator.next()
    #expect(device?.identityState == .present)
    #expect(device?.identityStatus == "In the Secure Enclave (ML-DSA-87)")
    #expect(device?.fingerprint.count == 64)
    #expect(device?.lingeringAuthorityWarning == nil)

    var serversIterator = several.servers().makeAsyncIterator()
    let servers = await serversIterator.next()
    let workstation = servers?.remotes.first { $0.name == "workstation" }
    #expect(workstation?.fingerprint.count == 64)
    #expect(workstation?.identityAlgorithm == "ML-DSA-87")
    #expect(workstation?.identityStorageClaim == "This machine reports keeping its key in hardware.")
    #expect(workstation?.identityUnknown == false)

    let homelab = servers?.remotes.first { $0.name == "homelab" }
    #expect(homelab?.identityAlgorithm == "ML-DSA-87")
    #expect(homelab?.identityStorageClaim == "This machine reports keeping its key in software.")

    let empty = FakeCore(.emptyServer)
    var emptyServersIterator = empty.servers().makeAsyncIterator()
    let emptyServers = await emptyServersIterator.next()
    let scratch = emptyServers?.remotes.first { $0.name == "scratch" }
    #expect(scratch?.identityAlgorithm == "P-256 with ML-DSA-65")
    #expect(
      scratch?.identityStorageClaim
        == "This machine reports splitting its key between hardware and software.")

    let pairAgainCore = FakeCore(.pairAgain)
    var pairAgainIterator = pairAgainCore.thisDevice().makeAsyncIterator()
    let recovered = await pairAgainIterator.next()
    #expect(recovered?.pairAgain != nil)
    #expect(recovered?.lingeringAuthorityWarning?.contains("old peer and relay login entries") == true)
  }

  @Test func debugKeychainPrefixDoesNotDoublePrefixUnprefixedLegacyAccount() {
    let store = KeychainPhoneBlobStore(
      accountPrefix: "ui-test-key-",
      unprefixedLegacyAccount: "ui-test-key"
    )
    #expect(store.fullAccount(for: "ui-test-key") == "ui-test-key")
    #expect(store.fullAccount(for: "shaman-pq-identity-1") == "ui-test-key-shaman-pq-identity-1")
  }
}
