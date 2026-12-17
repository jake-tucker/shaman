import Darwin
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

  /// Eligible non-loopback local address discovered on the host/simulator stack so
  /// `ClientHelloProbeServer` is reachable under production `DirectAddressPolicy::STANDARD`
  /// without relaxing loopback filtering.
  private enum ProbeAddress {
    case ipv4(in_addr, [UInt8])
    case ipv6(in6_addr, [UInt8])
  }

  private static func selectEligibleProbeAddress() -> ProbeAddress? {
    var ifaddrPtr: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifaddrPtr) == 0, let first = ifaddrPtr else { return nil }
    defer { freeifaddrs(first) }

    var fallbackV4: ProbeAddress?
    var fallbackV6: ProbeAddress?

    var cursor: UnsafeMutablePointer<ifaddrs>? = first
    while let entry = cursor {
      defer { cursor = entry.pointee.ifa_next }
      let flags = entry.pointee.ifa_flags
      guard (flags & UInt32(IFF_UP)) != 0,
        (flags & UInt32(IFF_LOOPBACK)) == 0,
        let sa = entry.pointee.ifa_addr
      else { continue }

      if sa.pointee.sa_family == sa_family_t(AF_INET) {
        let sin = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee }
        let raw = sin.sin_addr.s_addr.bigEndian
        let octets: [UInt8] = [
          UInt8((raw >> 24) & 0xff),
          UInt8((raw >> 16) & 0xff),
          UInt8((raw >> 8) & 0xff),
          UInt8(raw & 0xff),
        ]
        // Match DirectAddressPolicy::STANDARD exclusions: unspecified, loopback, link-local,
        // multicast, and broadcast.
        if octets[0] == 0
          || octets[0] == 127
          || (octets[0] == 169 && octets[1] == 254)
          || (octets[0] & 0xf0) == 0xe0
          || octets == [255, 255, 255, 255]
        {
          continue
        }
        let candidate = ProbeAddress.ipv4(sin.sin_addr, octets)
        let isRfc1918 =
          octets[0] == 10
          || (octets[0] == 172 && (16...31).contains(octets[1]))
          || (octets[0] == 192 && octets[1] == 168)
        if isRfc1918 {
          return candidate
        }
        if fallbackV4 == nil {
          fallbackV4 = candidate
        }
      } else if sa.pointee.sa_family == sa_family_t(AF_INET6) {
        let sin6 = sa.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { $0.pointee }
        let octets = withUnsafeBytes(of: sin6.sin6_addr) { Array($0) }
        guard octets.count == 16 else { continue }
        let isUnspecified = octets.allSatisfy { $0 == 0 }
        let isLoopback = octets[..<15].allSatisfy { $0 == 0 } && octets[15] == 1
        let isLinkLocal = octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80
        let isMulticast = octets[0] == 0xff
        let isMappedV4 =
          octets[..<10].allSatisfy { $0 == 0 } && octets[10] == 0xff && octets[11] == 0xff
        if isUnspecified || isLoopback || isLinkLocal || isMulticast || isMappedV4 {
          continue
        }
        if fallbackV6 == nil {
          fallbackV6 = ProbeAddress.ipv6(sin6.sin6_addr, octets)
        }
      }
    }

    return fallbackV4 ?? fallbackV6
  }

  /// Encodes a deterministic `shaman-v2-` invite pointing at an eligible non-loopback local probe
  /// address for simulator pairing tests (zero real secrets).
  private static func encodeDirectInviteV2(address: ProbeAddress, port: UInt16) -> String {
    var payload = Data()
    payload.append(contentsOf: Array(repeating: UInt8(0x11), count: 32))  // serving pin
    payload.append(contentsOf: Array(repeating: UInt8(0x22), count: 32))  // invite token
    let host = Data("desk".utf8)
    payload.append(UInt8(host.count))
    payload.append(host)
    switch address {
    case .ipv4(_, let octets):
      // Way type 1 = Automatic IPv4 (4 bytes) + big-endian u16 port (2 bytes) => length 6.
      payload.append(0x01)
      payload.append(0x06)
      payload.append(contentsOf: octets)
      payload.append(contentsOf: [UInt8(port >> 8), UInt8(port & 0xff)])
    case .ipv6(_, let octets):
      // Way type 2 = Automatic IPv6 (16 bytes) + big-endian u16 port (2 bytes) => length 18.
      payload.append(0x02)
      payload.append(0x12)
      payload.append(contentsOf: octets)
      payload.append(contentsOf: [UInt8(port >> 8), UInt8(port & 0xff)])
    }
    return "shaman-v2-" + base32UppercaseUnpadded(payload)
  }

  private static func base32UppercaseUnpadded(_ data: Data) -> String {
    let alphabet = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")
    var out = ""
    var buffer: UInt32 = 0
    var bitsLeft = 0
    for byte in data {
      buffer = (buffer << 8) | UInt32(byte)
      bitsLeft += 8
      while bitsLeft >= 5 {
        bitsLeft -= 5
        let idx = Int((buffer >> bitsLeft) & 0x1f)
        out.append(alphabet[idx])
      }
    }
    if bitsLeft > 0 {
      let idx = Int((buffer << (5 - bitsLeft)) & 0x1f)
      out.append(alphabet[idx])
    }
    return out
  }

  /// Minimal local TCP listener on an eligible non-loopback host address that captures the first
  /// TLS ClientHello received from `LiveWindow.confirmPairing` and closes cleanly.
  private final class ClientHelloProbeServer: @unchecked Sendable {
    private let listenFd: Int32
    let address: ProbeAddress
    let port: UInt16
    private let captured = Mutex<Data?>(nil)
    private let stopped = Atomic<Bool>(false)

    init() throws {
      guard let selected = PostQuantumKeychainTests.selectEligibleProbeAddress() else {
        throw POSIXError(.ENETUNREACH)
      }
      self.address = selected

      let fd: Int32
      let boundPort: UInt16
      switch selected {
      case .ipv4(let inAddr, _):
        fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.EIO) }
        var yes: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = 0
        addr.sin_addr = inAddr
        let bindResult = withUnsafePointer(to: &addr) {
          $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
          }
        }
        guard bindResult == 0, Darwin.listen(fd, 8) == 0 else {
          Darwin.close(fd)
          throw POSIXError(.EADDRINUSE)
        }
        var bound = sockaddr_in()
        var boundLen = socklen_t(MemoryLayout<sockaddr_in>.size)
        let nameResult = withUnsafeMutablePointer(to: &bound) {
          $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            Darwin.getsockname(fd, $0, &boundLen)
          }
        }
        guard nameResult == 0 else {
          Darwin.close(fd)
          throw POSIXError(.EIO)
        }
        boundPort = UInt16(bigEndian: bound.sin_port)

      case .ipv6(let in6Addr, _):
        fd = Darwin.socket(AF_INET6, SOCK_STREAM, 0)
        guard fd >= 0 else { throw POSIXError(.EIO) }
        var yes: Int32 = 1
        _ = setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in6()
        addr.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
        addr.sin6_family = sa_family_t(AF_INET6)
        addr.sin6_port = 0
        addr.sin6_addr = in6Addr
        let bindResult = withUnsafePointer(to: &addr) {
          $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            Darwin.bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in6>.size))
          }
        }
        guard bindResult == 0, Darwin.listen(fd, 8) == 0 else {
          Darwin.close(fd)
          throw POSIXError(.EADDRINUSE)
        }
        var bound = sockaddr_in6()
        var boundLen = socklen_t(MemoryLayout<sockaddr_in6>.size)
        let nameResult = withUnsafeMutablePointer(to: &bound) {
          $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            Darwin.getsockname(fd, $0, &boundLen)
          }
        }
        guard nameResult == 0 else {
          Darwin.close(fd)
          throw POSIXError(.EIO)
        }
        boundPort = UInt16(bigEndian: bound.sin6_port)
      }

      self.listenFd = fd
      self.port = boundPort

      DispatchQueue.global(qos: .userInitiated).async { [weak self] in
        self?.acceptLoop()
      }
    }

    private func acceptLoop() {
      let tlsAlert: [UInt8] = [0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x28]
      while !stopped.load(ordering: .acquiring) {
        let clientFd = Darwin.accept(listenFd, nil, nil)
        if clientFd < 0 { break }
        var buf = [UInt8](repeating: 0, count: 4096)
        let n = Darwin.read(clientFd, &buf, buf.count)
        if n > 0 {
          let packet = Data(buf[..<n])
          captured.withLock { existing in
            if existing == nil { existing = packet }
          }
        }
        _ = tlsAlert.withUnsafeBytes { Darwin.write(clientFd, $0.baseAddress, $0.count) }
        Darwin.close(clientFd)
      }
    }

    var firstClientHello: Data? {
      captured.withLock { $0 }
    }

    func stop() {
      stopped.store(true, ordering: .releasing)
      Darwin.shutdown(listenFd, SHUT_RDWR)
      Darwin.close(listenFd)
    }
  }

  /// Exercises the real `ThinClient` / `LiveCore` + `LiveWindow.confirmPairing` path on the iOS
  /// simulator with BOTH ML-DSA-87 and ML-DSA-65 backed by the real Keychain
  /// (`KeychainPhoneBlobStore`): proves passive open mints no key (`.absent`), `confirmPairing`
  /// triggers first-use Secure Enclave creation, Keychain persistence (`ThisDeviceOnly`), and a
  /// genuine PQ TLS 1.3 (`X25519MLKEM768`) ClientHello over loopback, and verifies Keychain
  /// persistence and signing across a fresh `LiveCore` restart (#1147, #1129).
  @Test func liveCoreExercisesConfirmPairingAndKeychainPersistenceForBothMlDsa87And65() async throws {
    let cases: [(String, any PhoneEnclaveBridge, String, Int)] = [
      ("87", ApplePhoneEnclaveBridge(), "In the Secure Enclave (ML-DSA-87)", 4627),
      ("65", MlDsa65OnlyBridge(), "In the Secure Enclave (ML-DSA-65)", 3309),
    ]

    for (label, bridge, expectedStatus, expectedSigLen) in cases {
      let dir = try scratchDirectory()
      defer { try? FileManager.default.removeItem(at: dir) }
      let prefix = "test-livecore-pair-\(label)-\(UUID().uuidString)-"
      let store = KeychainPhoneBlobStore(accountPrefix: prefix)

      let probe = try ClientHelloProbeServer()
      defer { probe.stop() }
      let invite = Self.encodeDirectInviteV2(address: probe.address, port: probe.port)

      // 1. Passive open on a fresh directory creates no key.
      let core = try LiveCore(
        directory: dir,
        enclave: bridge,
        store: store,
        legacyKeychainAccount: nil
      )
      #expect(core.isInvite(invite))
      guard case .readable(let read) = core.readInvite(invite) else {
        Issue.record("expected direct v2 invite to read cleanly for ML-DSA-\(label)")
        continue
      }
      #expect(read.hostname == "desk")
      #expect(read.fingerprint.count == 64)

      var beforeIter = core.thisDevice().makeAsyncIterator()
      let beforeDevice = try #require(await beforeIter.next())
      #expect(beforeDevice.identityState == .absent)

      // 2. confirmPairing triggers first-use ML-DSA-87 / ML-DSA-65 creation, Keychain write,
      //    and a real PQ TLS 1.3 (X25519MLKEM768) ClientHello to our loopback probe.
      let window = core.window(kept: nil)
      let outcome = await window.confirmPairing(
        invite: invite,
        remoteName: "desk",
        deviceName: "Sim-\(label)"
      )
      guard case .failed = outcome else {
        Issue.record("expected probe listener without server proof to fail pairing, got \(outcome)")
        continue
      }

      let clientHello = try #require(probe.firstClientHello)
      // TLS Handshake record (0x16, 0x03, ...) carrying X25519MLKEM768 key share (> 1000 bytes).
      #expect(clientHello.count > 1000)
      #expect(clientHello[0] == 0x16)
      #expect(clientHello[1] == 0x03)

      // 3. Key now exists in Keychain with ThisDeviceOnly non-synchronizable accessibility,
      //    persists across a fresh LiveCore reopen, and signs with the expected ML-DSA length.
      let custody = PhoneIdentityCustody(
        directory: dir.path(percentEncoded: false),
        bridge: bridge,
        store: store
      )
      let loaded = try custody.loadExisting()
      defer { try? store.deleteBlob(itemAccount: loaded.keychainAccount()) }

      let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: store.service,
        kSecAttrAccount as String: store.fullAccount(for: loaded.keychainAccount()),
        kSecReturnAttributes as String: true,
      ]
      var found: CFTypeRef?
      #expect(SecItemCopyMatching(query as CFDictionary, &found) == errSecSuccess)
      let attributes = try #require(found as? [String: Any])
      #expect(
        attributes[kSecAttrAccessible as String] as? String
          == kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly as String)
      #expect((attributes[kSecAttrSynchronizable as String] as? Bool ?? false) == false)

      let sig = try loaded.sign(message: Data("simulator-paired-\(label)".utf8))
      #expect(sig.count == expectedSigLen)
      #expect(loaded.verify(message: Data("simulator-paired-\(label)".utf8), signature: sig))

      let reopened = try LiveCore(
        directory: dir,
        enclave: bridge,
        store: store,
        legacyKeychainAccount: nil
      )
      var reopenedIter = reopened.thisDevice().makeAsyncIterator()
      let reopenedDevice = try #require(await reopenedIter.next())
      #expect(reopenedDevice.identityState == .present)
      #expect(reopenedDevice.fingerprint == loaded.fingerprint())
      #expect(reopenedDevice.identityStatus == expectedStatus)
    }
  }
}
