import Foundation
import Security

/// When a Secure Enclave key may sign, fixed as it is made: at any time after the phone's first unlock since it
/// started, on this phone alone, and never on a condition of Face ID or a passcode, which every reconnection would
/// prompt for.
enum KeyPolicy {
  static var accessibility: CFString { kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly }
  /// Signing alone: no user presence, biometry or passcode.
  static let flags: SecAccessControlCreateFlags = [.privateKeyUsage]

  static func accessControl() throws -> SecAccessControl {
    var error: Unmanaged<CFError>?
    guard let control = SecAccessControlCreateWithFlags(nil, accessibility, flags, &error) else {
      throw error!.takeRetainedValue() as Error
    }
    return control
  }
}

/// Where a key's blob is kept: the Keychain, or a stand-in for it in a test.
public protocol KeyStore: Sendable {
  /// The blob, or nothing where the item is absent.
  func read() throws(KeychainFailure) -> Data?
  /// Keeps `blob` where there is none.
  func add(_ blob: Data) throws(KeychainFailure)
  /// Removes the blob, where there is one.
  func remove() throws(KeychainFailure)
}

/// A generic-password Keychain item holding a key's blob, readable after the phone's first unlock since it started,
/// and kept on this phone alone, by no backup and no sync.
public struct KeyItem: KeyStore {
  /// The item the app keeps this phone's identity key in.
  public static let identity = KeyItem(account: "identity-key")
  /// The service every such item is kept under.
  public static let service = "com.jaketucker.shaman.identity"

  /// What names the item among the app's.
  public let account: String

  public init(account: String) {
    self.account = account
  }

  /// What finds the item.
  var query: [String: Any] {
    [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: Self.service,
      kSecAttrAccount as String: account,
    ]
  }

  public func read() throws(KeychainFailure) -> Data? {
    var query = self.query
    query[kSecReturnData as String] = true
    query[kSecMatchLimit as String] = kSecMatchLimitOne
    var found: CFTypeRef?
    let status = SecItemCopyMatching(query as CFDictionary, &found)
    switch status {
    case errSecSuccess:
      guard let blob = found as? Data else { throw KeychainFailure(status: errSecDecode) }
      return blob
    case errSecItemNotFound: return nil
    default: throw KeychainFailure(status: status)
    }
  }

  public func add(_ blob: Data) throws(KeychainFailure) {
    var item = query
    item[kSecValueData as String] = blob
    item[kSecAttrAccessible as String] = KeyPolicy.accessibility
    item[kSecAttrSynchronizable as String] = false
    let status = SecItemAdd(item as CFDictionary, nil)
    guard status == errSecSuccess else { throw KeychainFailure(status: status) }
  }

  public func remove() throws(KeychainFailure) {
    let status = SecItemDelete(query as CFDictionary)
    guard status == errSecSuccess || status == errSecItemNotFound else { throw KeychainFailure(status: status) }
  }
}

/// What the Keychain said where it did not do as asked.
public struct KeychainFailure: LocalizedError, Equatable {
  public let status: OSStatus

  public init(status: OSStatus) {
    self.status = status
  }

  /// The Keychain's own words for it.
  public var message: String {
    SecCopyErrorMessageString(status, nil) as String? ?? "error \(status)"
  }

  public var errorDescription: String? { message }
}
