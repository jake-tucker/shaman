// This Mac's Secure Enclave, as Shaman's server asks it for its identity key (ADR-0097, ADR-0116): a C ABI over
// CryptoKit, built by this crate's build script into a static library the `shaman` binary links. Nothing here touches a
// keychain: a key is made and opened from its opaque blob, which the caller wraps in an `AppleKeyEnvelope` and keeps
// where it likes.
//
// Callers MUST validate the `AppleKeyEnvelope` header, algorithm tag, and checksum BEFORE calling
// `shaman_se_open_for`, because passing a Secure Enclave blob to the wrong CryptoKit algorithm initializer can abort
// the process.
//
// Every call that can fail answers with one of the codes below, the `NSError.code` of the error that decided it in
// `error_code`, and the words of every error in the chain, so the caller tells a chip that refuses a key for good from
// one that asks for this Mac to be unlocked or lacks OS support for an algorithm without reading any words. Each code
// is decided by an error's domain and code together, never by a code alone, as a refusal for good ends the server's
// identity.
// Bytes answered are allocated here and given back to `shaman_se_free_bytes`; a key's handle to
// `shaman_se_free_handle`.
//
// Every call that reaches CryptoKit does so within an autorelease pool of its own. A Rust thread has none, so what
// CryptoKit and Foundation autorelease would otherwise stay until the thread exits, which a Server's do not.

import CryptoKit
import Foundation
import Security

/// It did as asked.
private let ok: Int32 = 0
/// This Mac has no Secure Enclave.
private let unavailable: Int32 = 1
/// The Secure Enclave refuses the key for good: one made on another Mac, or invalidated.
private let permanentChipRefusal: Int32 = 2
/// The Secure Enclave asks for this Mac to be unlocked first.
private let authOrLock: Int32 = 3
/// It failed otherwise, as `error_code` and the message say.
private let other: Int32 = 4
/// Confirmed lack of OS or Secure Enclave support for the requested algorithm (e.g., ML-DSA on pre-macOS 26).
private let algorithmUnsupported: Int32 = 5

/// Algorithm support answers for `shaman_se_algorithm_support`.
private let supportAvailable: Int32 = 0
private let supportNoSecureEnclave: Int32 = 1
private let supportUnsupportedOsVersion: Int32 = 2
private let supportMissingSdkSupport: Int32 = 3

/// Algorithm tags matching `AppleEnvelopeAlgorithm`.
private let algMlDsa87: Int32 = 1
private let algMlDsa65: Int32 = 2
private let algP256: Int32 = 3

/// CryptoTokenKit's error domain, as `TKErrorDomain` names it.
private let tokenErrorDomain = "CryptoTokenKit"
/// `TKErrorCodeNotImplemented`: the chip or token does not implement this algorithm or operation.
private let notImplemented = -1
/// `TKErrorCodeCorruptedData`: the key's blob is not this chip's.
private let corruptedData = -3
/// `TKErrorCodeAuthenticationNeeded`: the chip asks for this Mac to be unlocked.
private let authenticationNeeded = -9
/// `TKErrorCodeInvalidatedDeviceKey`: the key the blob names was invalidated.
private let invalidatedDeviceKey = -10
/// The Apple Keystore's error domain.
private let keystoreErrorDomain = "AKSError"
/// The Apple Keystore's refusal of a key another chip made.
private let keystoreRefusal = -536_362_989
/// `errSecUnimplemented`, as Security answers for an unsupported algorithm.
private let unimplementedStatus = Int(errSecUnimplemented)
/// `errSecInteractionNotAllowed`, as Security answers while this Mac is locked, before its first unlock since it
/// started.
private let interactionNotAllowed = Int(errSecInteractionNotAllowed)
/// LocalAuthentication's error domain, as `LAErrorDomain` names it.
private let localAuthenticationErrorDomain = "com.apple.LocalAuthentication"
/// `LAError.notInteractive`: unlocking was asked for, and nobody can be asked.
private let notInteractive = -1004

/// A key opened from its blob, as a handle holds it. Type-erases the algorithm-specific CryptoKit `PrivateKey` behind
/// a `Sendable` signing closure so this class carries no macOS 26 availability requirement when linked for macOS 11.
private final class Key: Sendable {
  let signBlock: @Sendable (Data) throws -> Data

  init(_ signBlock: @escaping @Sendable (Data) throws -> Data) {
    self.signBlock = signBlock
  }
}

/// Access control for every Secure Enclave key Shaman creates: usable after first unlock, on this Mac alone,
/// signing only, with no user presence / biometry / passcode prompt.
private func makeAccessControl() throws -> SecAccessControl {
  var error: Unmanaged<CFError>?
  guard
    let access = SecAccessControlCreateWithFlags(
      nil, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly, [.privateKeyUsage], &error)
  else {
    throw error?.takeRetainedValue() ?? NSError(domain: NSOSStatusErrorDomain, code: Int(errSecParam))
  }
  return access
}

/// Whether this Mac has a Secure Enclave to keep keys in.
@_cdecl("shaman_se_is_available")
public func shamanSeIsAvailable() -> Bool {
  autoreleasepool {
    SecureEnclave.isAvailable
  }
}

/// Whether this Mac, running macOS version, and build SDK offer the Secure Enclave API for `algorithm`.
@_cdecl("shaman_se_algorithm_support")
public func shamanSeAlgorithmSupport(_ algorithm: Int32) -> Int32 {
  autoreleasepool { () -> Int32 in
    guard SecureEnclave.isAvailable else { return supportNoSecureEnclave }
    switch algorithm {
    case algP256:
      return supportAvailable
    case algMlDsa87, algMlDsa65:
      #if SHAMAN_MACOS_26_SDK
        if #available(macOS 26.0, *) {
          return supportAvailable
        } else {
          return supportUnsupportedOsVersion
        }
      #else
        return supportMissingSdkSupport
      #endif
    default:
      return supportUnsupportedOsVersion
    }
  }
}

/// Makes a new key for `algorithm` (`1 = ML-DSA-87`, `2 = ML-DSA-65`, `3 = P-256`), usable after first unlock on this
/// Mac alone with no prompt.
///
/// Outputs the opaque `dataRepresentation` blob and the public key bytes:
/// - `ML-DSA-87`: 2592-byte raw FIPS 204 public key
/// - `ML-DSA-65`: 1952-byte raw FIPS 204 public key
/// - `P-256`: 91-byte DER SubjectPublicKeyInfo
@_cdecl("shaman_se_create_for")
public func shamanSeCreateFor(
  _ algorithm: Int32,
  _ outBlob: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outBlobLen: UnsafeMutablePointer<Int>,
  _ outPublicKey: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outPublicKeyLen: UnsafeMutablePointer<Int>,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  autoreleasepool { () -> Int32 in
    guard SecureEnclave.isAvailable else { return unavailable }
    do {
      let access = try makeAccessControl()
      switch algorithm {
      case algP256:
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
        give(key.dataRepresentation, outBlob, outBlobLen)
        give(key.publicKey.derRepresentation, outPublicKey, outPublicKeyLen)
        return ok
      case algMlDsa87:
        #if SHAMAN_MACOS_26_SDK
          guard #available(macOS 26.0, *) else {
            give(
              Data("Secure Enclave ML-DSA-87 requires macOS 26 or later".utf8),
              outMessage, outMessageLen)
            return algorithmUnsupported
          }
          let key = try SecureEnclave.MLDSA87.PrivateKey(accessControl: access)
          give(key.dataRepresentation, outBlob, outBlobLen)
          give(key.publicKey.rawRepresentation, outPublicKey, outPublicKeyLen)
          return ok
        #else
          give(
            Data("Secure Enclave ML-DSA-87 requires a macOS 26 or later SDK and OS".utf8),
            outMessage, outMessageLen)
          return algorithmUnsupported
        #endif
      case algMlDsa65:
        #if SHAMAN_MACOS_26_SDK
          guard #available(macOS 26.0, *) else {
            give(
              Data("Secure Enclave ML-DSA-65 requires macOS 26 or later".utf8),
              outMessage, outMessageLen)
            return algorithmUnsupported
          }
          let key = try SecureEnclave.MLDSA65.PrivateKey(accessControl: access)
          give(key.dataRepresentation, outBlob, outBlobLen)
          give(key.publicKey.rawRepresentation, outPublicKey, outPublicKeyLen)
          return ok
        #else
          give(
            Data("Secure Enclave ML-DSA-65 requires a macOS 26 or later SDK and OS".utf8),
            outMessage, outMessageLen)
          return algorithmUnsupported
        #endif
      default:
        give(Data("unsupported Secure Enclave algorithm tag \(algorithm)".utf8), outMessage, outMessageLen)
        return algorithmUnsupported
      }
    } catch {
      return failed(error, outErrorCode, outMessage, outMessageLen)
    }
  }
}

/// Opens the key `blob` names using the exact CryptoKit initializer for `algorithm`.
///
/// The caller MUST have validated the Shaman `AppleKeyEnvelope` format, checksum, and algorithm tag before calling
/// this function.
@_cdecl("shaman_se_open_for")
public func shamanSeOpenFor(
  _ algorithm: Int32,
  _ blob: UnsafePointer<UInt8>,
  _ blobLen: Int,
  _ outHandle: UnsafeMutablePointer<UnsafeMutableRawPointer?>,
  _ outPublicKey: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outPublicKeyLen: UnsafeMutablePointer<Int>,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  autoreleasepool { () -> Int32 in
    guard SecureEnclave.isAvailable else { return unavailable }
    let data = Data(bytes: blob, count: blobLen)
    do {
      switch algorithm {
      case algP256:
        let key = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: data)
        give(key.publicKey.derRepresentation, outPublicKey, outPublicKeyLen)
        outHandle.pointee = Unmanaged.passRetained(
          Key { message in try key.signature(for: message).derRepresentation }
        ).toOpaque()
        return ok
      case algMlDsa87:
        #if SHAMAN_MACOS_26_SDK
          guard #available(macOS 26.0, *) else {
            give(
              Data("Secure Enclave ML-DSA-87 requires macOS 26 or later".utf8),
              outMessage, outMessageLen)
            return algorithmUnsupported
          }
          let key = try SecureEnclave.MLDSA87.PrivateKey(dataRepresentation: data)
          give(key.publicKey.rawRepresentation, outPublicKey, outPublicKeyLen)
          outHandle.pointee = Unmanaged.passRetained(
            Key { message in try key.signature(for: message) }
          ).toOpaque()
          return ok
        #else
          give(
            Data("Secure Enclave ML-DSA-87 requires a macOS 26 or later SDK and OS".utf8),
            outMessage, outMessageLen)
          return algorithmUnsupported
        #endif
      case algMlDsa65:
        #if SHAMAN_MACOS_26_SDK
          guard #available(macOS 26.0, *) else {
            give(
              Data("Secure Enclave ML-DSA-65 requires macOS 26 or later".utf8),
              outMessage, outMessageLen)
            return algorithmUnsupported
          }
          let key = try SecureEnclave.MLDSA65.PrivateKey(dataRepresentation: data)
          give(key.publicKey.rawRepresentation, outPublicKey, outPublicKeyLen)
          outHandle.pointee = Unmanaged.passRetained(
            Key { message in try key.signature(for: message) }
          ).toOpaque()
          return ok
        #else
          give(
            Data("Secure Enclave ML-DSA-65 requires a macOS 26 or later SDK and OS".utf8),
            outMessage, outMessageLen)
          return algorithmUnsupported
        #endif
      default:
        give(Data("unsupported Secure Enclave algorithm tag \(algorithm)".utf8), outMessage, outMessageLen)
        return algorithmUnsupported
      }
    } catch {
      return failed(error, outErrorCode, outMessage, outMessageLen)
    }
  }
}

/// Signs `message` with the opened key:
/// - `ML-DSA-87`: 4627-byte pure ML-DSA signature (empty context)
/// - `ML-DSA-65`: 3309-byte pure ML-DSA signature (empty context)
/// - `P-256`: ASN.1 DER ECDSA signature over SHA-256(message)
@_cdecl("shaman_se_sign")
public func shamanSeSign(
  _ handle: UnsafeMutableRawPointer,
  _ message: UnsafePointer<UInt8>,
  _ messageLen: Int,
  _ outSignature: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outSignatureLen: UnsafeMutablePointer<Int>,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  autoreleasepool { () -> Int32 in
    let key = Unmanaged<Key>.fromOpaque(handle).takeUnretainedValue()
    do {
      let signature = try key.signBlock(Data(bytes: message, count: messageLen))
      give(signature, outSignature, outSignatureLen)
      return ok
    } catch {
      return failed(error, outErrorCode, outMessage, outMessageLen)
    }
  }
}

/// Lets go of a key's handle.
@_cdecl("shaman_se_free_handle")
public func shamanSeFreeHandle(_ handle: UnsafeMutableRawPointer) {
  autoreleasepool {
    Unmanaged<Key>.fromOpaque(handle).release()
  }
}

/// Lets go of bytes answered by a call above.
@_cdecl("shaman_se_free_bytes")
public func shamanSeFreeBytes(_ bytes: UnsafeMutablePointer<UInt8>?, _ len: Int) {
  bytes?.deallocate()
}

/// Hands `data` to the caller as bytes it gives back to `shaman_se_free_bytes`.
private func give(
  _ data: Data,
  _ out: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outLen: UnsafeMutablePointer<Int>
) {
  let bytes = UnsafeMutablePointer<UInt8>.allocate(capacity: max(data.count, 1))
  data.copyBytes(to: bytes, count: data.count)
  out.pointee = bytes
  outLen.pointee = data.count
}

/// The code `error` answers as, the `NSError.code` of the error that decided it handed to the caller in
/// `outErrorCode`, and the words of every error in its chain in `outMessage`.
private func failed(
  _ error: Error,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  let chain = chain(of: error as NSError)
  let decided = chain.lazy.compactMap { error in code(of: error).map { (error, $0) } }.first
  outErrorCode.pointee = Int64((decided?.0 ?? chain[0]).code)
  let said = chain.map { "\($0.domain) \($0.code): \($0.localizedDescription)" }.joined(separator: "; beneath it, ")
  give(Data(said.utf8), outMessage, outMessageLen)
  return decided?.1 ?? other
}

/// `error`, and every error beneath it, outermost first.
private func chain(of error: NSError) -> [NSError] {
  var chain = [error]
  while chain.count < 8, let beneath = chain.last?.userInfo[NSUnderlyingErrorKey] as? NSError {
    chain.append(beneath)
  }
  return chain
}

/// The code `error` alone answers as, by its domain and code together: none, where it says nothing of either.
private func code(of error: NSError) -> Int32? {
  switch (error.domain, error.code) {
  case (tokenErrorDomain, notImplemented), (NSOSStatusErrorDomain, unimplementedStatus):
    return algorithmUnsupported
  case (tokenErrorDomain, corruptedData), (tokenErrorDomain, invalidatedDeviceKey),
    (keystoreErrorDomain, keystoreRefusal):
    return permanentChipRefusal
  case (tokenErrorDomain, authenticationNeeded), (NSOSStatusErrorDomain, interactionNotAllowed),
    (localAuthenticationErrorDomain, notInteractive):
    return authOrLock
  default:
    return nil
  }
}
