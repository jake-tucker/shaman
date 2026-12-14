import CryptoKit
import Foundation
import Security
import ShamanCore

/// CryptoKit Secure Enclave bridge for post-quantum iPhone identities (ADR-0116, Spec #1130, #1134).
///
/// The phone never serves and never chooses hybrid or software storage: this bridge exposes
/// Secure Enclave ML-DSA-87 and ML-DSA-65 only. Rust (`PhoneIdentityCustody`) validates the
/// Shaman `AppleKeyEnvelope` format, algorithm tag, and BLAKE3 checksum against `phone-identity.json`
/// **before** calling `openKey(algorithm:rawBlob:)`, so a damaged or swapped blob never reaches a
/// CryptoKit initializer.
public final class ApplePhoneEnclaveBridge: PhoneEnclaveBridge {
  public init() {}

  public func isAvailable() -> Bool {
    SecureEnclave.isAvailable
  }

  public func supportsAlgorithm(algorithm: PhoneKeyAlgorithm) -> Bool {
    guard SecureEnclave.isAvailable else { return false }
    switch algorithm {
    case .mlDsa87, .mlDsa65:
      return true
    }
  }

  public func createKey(algorithm: PhoneKeyAlgorithm) throws -> PhoneCreatedKey {
    guard SecureEnclave.isAvailable else {
      throw PhoneEnclaveError.Unavailable(message: "This phone has no Secure Enclave to keep an identity key in.")
    }
    do {
      let access = try KeyPolicy.accessControl()
      switch algorithm {
      case .mlDsa87:
        let key = try SecureEnclave.MLDSA87.PrivateKey(accessControl: access)
        return PhoneCreatedKey(rawBlob: key.dataRepresentation, rawPublicKey: key.publicKey.rawRepresentation)
      case .mlDsa65:
        let key = try SecureEnclave.MLDSA65.PrivateKey(accessControl: access)
        return PhoneCreatedKey(rawBlob: key.dataRepresentation, rawPublicKey: key.publicKey.rawRepresentation)
      }
    } catch {
      throw AppleEnclaveErrorClassifier.classify(error)
    }
  }

  public func openKey(algorithm: PhoneKeyAlgorithm, rawBlob: Data) throws -> PhoneEnclaveKey {
    guard SecureEnclave.isAvailable else {
      throw PhoneEnclaveError.Unavailable(message: "This phone has no Secure Enclave to open an identity key in.")
    }
    do {
      switch algorithm {
      case .mlDsa87:
        let key = try SecureEnclave.MLDSA87.PrivateKey(dataRepresentation: rawBlob)
        return ApplePhoneEnclaveKey(mlDsa87: key)
      case .mlDsa65:
        let key = try SecureEnclave.MLDSA65.PrivateKey(dataRepresentation: rawBlob)
        return ApplePhoneEnclaveKey(mlDsa65: key)
      }
    } catch {
      throw AppleEnclaveErrorClassifier.classify(error)
    }
  }
}

/// An opened Secure Enclave ML-DSA-87 or ML-DSA-65 private key handle held in Swift.
public final class ApplePhoneEnclaveKey: PhoneEnclaveKey {
  private enum Storage: Sendable {
    case mlDsa87(SecureEnclave.MLDSA87.PrivateKey)
    case mlDsa65(SecureEnclave.MLDSA65.PrivateKey)
  }

  private let storage: Storage

  init(mlDsa87: SecureEnclave.MLDSA87.PrivateKey) {
    storage = .mlDsa87(mlDsa87)
  }

  init(mlDsa65: SecureEnclave.MLDSA65.PrivateKey) {
    storage = .mlDsa65(mlDsa65)
  }

  public func rawPublicKey() -> Data {
    switch storage {
    case .mlDsa87(let key): key.publicKey.rawRepresentation
    case .mlDsa65(let key): key.publicKey.rawRepresentation
    }
  }

  public func sign(message: Data) throws -> Data {
    do {
      switch storage {
      case .mlDsa87(let key): return try key.signature(for: message)
      case .mlDsa65(let key): return try key.signature(for: message)
      }
    } catch {
      throw AppleEnclaveErrorClassifier.classify(error)
    }
  }
}

/// Conservative domain + code classifier matching `crates/shaman-macos-enclave/swift/Enclave.swift`.
/// Only confirmed lack of support maps to `.AlgorithmUnsupported`; only confirmed permanent chip
/// refusals map to `.PermanentChipRefusal`; locks map to `.AuthOrLock`; everything else maps to `.Other`.
enum AppleEnclaveErrorClassifier {
  private static let tokenErrorDomain = "CryptoTokenKit"
  private static let notImplemented = -1
  private static let corruptedData = -3
  private static let authenticationNeeded = -9
  private static let invalidatedDeviceKey = -10
  private static let keystoreErrorDomain = "AKSError"
  private static let keystoreRefusal = -536_362_989
  private static let unimplementedStatus = Int(errSecUnimplemented)
  private static let interactionNotAllowed = Int(errSecInteractionNotAllowed)
  private static let localAuthenticationErrorDomain = "com.apple.LocalAuthentication"
  private static let notInteractive = -1004

  static func classify(_ error: Error) -> PhoneEnclaveError {
    if let already = error as? PhoneEnclaveError {
      return already
    }
    let nsChain = chain(of: error as NSError)
    let message = nsChain.map { "\($0.domain) \($0.code): \($0.localizedDescription)" }.joined(
      separator: "; beneath it, ")
    for item in nsChain {
      switch (item.domain, item.code) {
      case (tokenErrorDomain, notImplemented), (NSOSStatusErrorDomain, unimplementedStatus):
        return .AlgorithmUnsupported(message: message)
      case (tokenErrorDomain, corruptedData), (tokenErrorDomain, invalidatedDeviceKey),
        (keystoreErrorDomain, keystoreRefusal):
        return .PermanentChipRefusal(message: message)
      case (tokenErrorDomain, authenticationNeeded), (NSOSStatusErrorDomain, interactionNotAllowed),
        (localAuthenticationErrorDomain, notInteractive):
        return .AuthOrLock(message: message)
      default:
        continue
      }
    }
    return .Other(message: message)
  }

  private static func chain(of error: NSError) -> [NSError] {
    var result = [error]
    while result.count < 8, let beneath = result.last?.userInfo[NSUnderlyingErrorKey] as? NSError {
      result.append(beneath)
    }
    return result
  }
}

/// Keychain persistence for enveloped Secure Enclave blobs (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`,
/// never synced, never backed up).
public final class KeychainPhoneBlobStore: PhoneBlobStore {
  public let service: String
  public let accountPrefix: String
  /// Legacy Keychain account that must be addressed verbatim rather than prefixed
  /// (used in `#if DEBUG` when `SHAMAN_KEY_ITEM` isolates both the legacy account
  /// and prefixed post-quantum items).
  public let unprefixedLegacyAccount: String?

  public init(
    service: String = KeyItem.service,
    accountPrefix: String = "",
    unprefixedLegacyAccount: String? = nil
  ) {
    self.service = service
    self.accountPrefix = accountPrefix
    self.unprefixedLegacyAccount = unprefixedLegacyAccount
  }

  public func fullAccount(for itemAccount: String) -> String {
    if let unprefixedLegacyAccount, itemAccount == unprefixedLegacyAccount {
      return itemAccount
    }
    return accountPrefix + itemAccount
  }

  private func baseQuery(for itemAccount: String) -> [String: Any] {
    [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: service,
      kSecAttrAccount as String: fullAccount(for: itemAccount),
    ]
  }

  public func readBlob(itemAccount: String) throws -> Data? {
    var query = baseQuery(for: itemAccount)
    query[kSecReturnData as String] = true
    query[kSecMatchLimit as String] = kSecMatchLimitOne
    var found: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &found)
    switch status {
    case errSecSuccess:
      guard let data = found as? Data else {
        throw PhoneStoreError.Failed(message: KeychainFailure(status: errSecDecode).message)
      }
      return data
    case errSecItemNotFound:
      return nil
    default:
      throw storeError(status)
    }
  }

  public func writeBlob(itemAccount: String, envelopeBytes: Data) throws {
    var item = baseQuery(for: itemAccount)
    item[kSecValueData as String] = envelopeBytes
    item[kSecAttrAccessible as String] = KeyPolicy.accessibility
    item[kSecAttrSynchronizable as String] = false
    let status = SecItemAdd(item as CFDictionary, nil)
    if status == errSecDuplicateItem {
      let update: [String: Any] = [
        kSecValueData as String: envelopeBytes,
        kSecAttrAccessible as String: KeyPolicy.accessibility,
      ]
      let updateStatus = SecItemUpdate(baseQuery(for: itemAccount) as CFDictionary, update as CFDictionary)
      guard updateStatus == errSecSuccess else { throw storeError(updateStatus) }
      return
    }
    guard status == errSecSuccess else { throw storeError(status) }
  }

  public func deleteBlob(itemAccount: String) throws {
    let status = SecItemDelete(baseQuery(for: itemAccount) as CFDictionary)
    guard status == errSecSuccess || status == errSecItemNotFound else { throw storeError(status) }
  }

  private func storeError(_ status: OSStatus) -> PhoneStoreError {
    let failure = KeychainFailure(status: status)
    switch status {
    case errSecInteractionNotAllowed, errSecAuthFailed:
      return .Locked(message: failure.message)
    default:
      return .Failed(message: failure.message)
    }
  }
}
