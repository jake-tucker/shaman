// This Mac's Secure Enclave, as Shaman's server asks it for its identity key (ADR-0097): a C ABI over CryptoKit, built
// by this crate's build script into a static library the `shaman` binary links. Nothing here touches a keychain: a key
// is made and opened from its opaque blob, which the caller keeps where it likes.
//
// Every call that can fail answers with one of the codes below, the `NSError.code` of the error that decided it in
// `error_code`, and the words of every error in the chain, so the caller tells a chip that refuses a key for good from
// one that asks for this Mac to be unlocked without reading any words. Each code is decided by an error's domain and
// code together, never by a code alone, as a refusal for good ends the server's identity.
// Bytes answered are allocated here and given back to `shaman_se_free_bytes`; a key's handle to
// `shaman_se_free_handle`.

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

/// CryptoTokenKit's error domain, as `TKErrorDomain` names it.
private let tokenErrorDomain = "CryptoTokenKit"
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
/// `errSecInteractionNotAllowed`, as Security answers while this Mac is locked, before its first unlock since it
/// started.
private let interactionNotAllowed = Int(errSecInteractionNotAllowed)
/// LocalAuthentication's error domain, as `LAErrorDomain` names it.
private let localAuthenticationErrorDomain = "com.apple.LocalAuthentication"
/// `LAError.notInteractive`: unlocking was asked for, and nobody can be asked.
private let notInteractive = -1004

/// A key opened from its blob, as a handle holds it.
private final class Key {
  let key: SecureEnclave.P256.Signing.PrivateKey

  init(_ key: SecureEnclave.P256.Signing.PrivateKey) {
    self.key = key
  }
}

/// Whether this Mac has a Secure Enclave to keep keys in.
@_cdecl("shaman_se_is_available")
public func shamanSeIsAvailable() -> Bool {
  SecureEnclave.isAvailable
}

/// Makes a new key, which may sign at any time after this Mac's first unlock since it started, on this Mac alone, with
/// no prompt: its opaque blob and its DER SubjectPublicKeyInfo.
@_cdecl("shaman_se_create")
public func shamanSeCreate(
  _ outBlob: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outBlobLen: UnsafeMutablePointer<Int>,
  _ outSpki: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outSpkiLen: UnsafeMutablePointer<Int>,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  guard SecureEnclave.isAvailable else { return unavailable }
  do {
    var error: Unmanaged<CFError>?
    guard
      let access = SecAccessControlCreateWithFlags(
        nil, kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly, [.privateKeyUsage], &error)
    else {
      throw error?.takeRetainedValue() ?? NSError(domain: NSOSStatusErrorDomain, code: Int(errSecParam))
    }
    let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: access)
    give(key.dataRepresentation, outBlob, outBlobLen)
    give(key.publicKey.derRepresentation, outSpki, outSpkiLen)
    return ok
  } catch {
    return failed(error, outErrorCode, outMessage, outMessageLen)
  }
}

/// Opens the key `blob` names: a handle to sign with, and its DER SubjectPublicKeyInfo. A blob of another Mac's chip
/// may open, and be refused only as it first signs.
@_cdecl("shaman_se_open")
public func shamanSeOpen(
  _ blob: UnsafePointer<UInt8>,
  _ blobLen: Int,
  _ outHandle: UnsafeMutablePointer<UnsafeMutableRawPointer?>,
  _ outSpki: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outSpkiLen: UnsafeMutablePointer<Int>,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  guard SecureEnclave.isAvailable else { return unavailable }
  do {
    let key = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: Data(bytes: blob, count: blobLen))
    give(key.publicKey.derRepresentation, outSpki, outSpkiLen)
    outHandle.pointee = Unmanaged.passRetained(Key(key)).toOpaque()
    return ok
  } catch {
    return failed(error, outErrorCode, outMessage, outMessageLen)
  }
}

/// The key's ECDSA signature over the SHA-256 digest of `message`, as ASN.1 DER.
@_cdecl("shaman_se_sign")
public func shamanSeSign(
  _ handle: UnsafeMutableRawPointer,
  _ message: UnsafePointer<UInt8>,
  _ messageLen: Int,
  _ outDer: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outDerLen: UnsafeMutablePointer<Int>,
  _ outErrorCode: UnsafeMutablePointer<Int64>,
  _ outMessage: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
  _ outMessageLen: UnsafeMutablePointer<Int>
) -> Int32 {
  let key = Unmanaged<Key>.fromOpaque(handle).takeUnretainedValue()
  do {
    let signature = try key.key.signature(for: Data(bytes: message, count: messageLen))
    give(signature.derRepresentation, outDer, outDerLen)
    return ok
  } catch {
    return failed(error, outErrorCode, outMessage, outMessageLen)
  }
}

/// Lets go of a key's handle.
@_cdecl("shaman_se_free_handle")
public func shamanSeFreeHandle(_ handle: UnsafeMutableRawPointer) {
  Unmanaged<Key>.fromOpaque(handle).release()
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
