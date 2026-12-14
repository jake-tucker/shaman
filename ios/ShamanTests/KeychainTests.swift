import Foundation
import Security
import ShamanUI
import Testing

/// The Keychain item the identity key's blob is kept in, as the app reaches it. These run hosted in the app, whose
/// signature carries the entitlement the Keychain asks of whatever reaches it; the package's own tests have none.
@Suite struct KeychainTests {
  /// An item of the test's own, removed afterwards.
  private let item = KeyItem(account: "test-\(UUID().uuidString)")

  @Test func anAbsentItemIsSaidToBeAbsentAndAKeptBlobIsReadBack() throws {
    defer { try? item.remove() }
    #expect(try item.read() == nil)
    let blob = Data("a blob".utf8)
    try item.add(blob)
    #expect(try item.read() == blob)
    #expect(throws: KeychainFailure(status: errSecDuplicateItem)) { try item.add(blob) }
    try item.remove()
    #expect(try item.read() == nil)
    try item.remove()
  }
}
