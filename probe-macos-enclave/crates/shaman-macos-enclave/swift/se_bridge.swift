import CryptoKit
import Foundation
import Security

private final class KeyBox: @unchecked Sendable {
    let key: SecureEnclave.P256.Signing.PrivateKey
    init(_ key: SecureEnclave.P256.Signing.PrivateKey) {
        self.key = key
    }
}

private func writeError(
    _ err: Error,
    domainOut: UnsafeMutablePointer<Int32>?,
    codeOut: UnsafeMutablePointer<Int32>?,
    underlyingOut: UnsafeMutablePointer<Int32>?
) {
    let ns = err as NSError
    let domainKind: Int32
    switch ns.domain {
    case "CryptoTokenKit":
        domainKind = 1
    case NSOSStatusErrorDomain:
        domainKind = 2
    case "CryptoKit.CryptoKitError":
        domainKind = 3
    default:
        domainKind = 0
    }
    domainOut?.pointee = domainKind
    codeOut?.pointee = Int32(clamping: ns.code)
    if let underlying = ns.userInfo[NSUnderlyingErrorKey] as? NSError {
        underlyingOut?.pointee = Int32(clamping: underlying.code)
    } else {
        underlyingOut?.pointee = 0
    }
}

@_cdecl("shaman_se_is_available")
public func shamanSEIsAvailable() -> Bool {
    return SecureEnclave.isAvailable
}

@_cdecl("shaman_se_generate")
public func shamanSEGenerate(
    outHandle: UnsafeMutablePointer<UnsafeMutableRawPointer?>,
    outBlob: UnsafeMutablePointer<UInt8>,
    blobCap: Int,
    outBlobLen: UnsafeMutablePointer<Int>,
    errDomain: UnsafeMutablePointer<Int32>?,
    errCode: UnsafeMutablePointer<Int32>?,
    errUnderlying: UnsafeMutablePointer<Int32>?
) -> Int32 {
    var cfErr: Unmanaged<CFError>?
    guard let ac = SecAccessControlCreateWithFlags(
        kCFAllocatorDefault,
        kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        [.privateKeyUsage],
        &cfErr
    ) else {
        if let e = cfErr?.takeRetainedValue() {
            writeError(e as Error, domainOut: errDomain, codeOut: errCode, underlyingOut: errUnderlying)
        }
        return -1
    }

    do {
        let key = try SecureEnclave.P256.Signing.PrivateKey(accessControl: ac)
        let rep = key.dataRepresentation
        outBlobLen.pointee = rep.count
        guard rep.count <= blobCap else {
            return -2
        }
        rep.copyBytes(to: outBlob, count: rep.count)
        let box = KeyBox(key)
        outHandle.pointee = Unmanaged.passRetained(box).toOpaque()
        return 0
    } catch {
        writeError(error, domainOut: errDomain, codeOut: errCode, underlyingOut: errUnderlying)
        return -1
    }
}

@_cdecl("shaman_se_load")
public func shamanSELoad(
    blob: UnsafePointer<UInt8>,
    blobLen: Int,
    outHandle: UnsafeMutablePointer<UnsafeMutableRawPointer?>,
    errDomain: UnsafeMutablePointer<Int32>?,
    errCode: UnsafeMutablePointer<Int32>?,
    errUnderlying: UnsafeMutablePointer<Int32>?
) -> Int32 {
    let data = Data(bytes: blob, count: blobLen)
    do {
        let key = try SecureEnclave.P256.Signing.PrivateKey(dataRepresentation: data)
        let box = KeyBox(key)
        outHandle.pointee = Unmanaged.passRetained(box).toOpaque()
        return 0
    } catch {
        writeError(error, domainOut: errDomain, codeOut: errCode, underlyingOut: errUnderlying)
        return -1
    }
}

@_cdecl("shaman_se_public_key_der")
public func shamanSEPublicKeyDer(
    handle: UnsafeMutableRawPointer,
    outDer: UnsafeMutablePointer<UInt8>,
    derCap: Int,
    outDerLen: UnsafeMutablePointer<Int>
) -> Int32 {
    let box = Unmanaged<KeyBox>.fromOpaque(handle).takeUnretainedValue()
    let der = box.key.publicKey.derRepresentation
    outDerLen.pointee = der.count
    guard der.count <= derCap else {
        return -2
    }
    der.copyBytes(to: outDer, count: der.count)
    return 0
}

@_cdecl("shaman_se_sign")
public func shamanSESign(
    handle: UnsafeMutableRawPointer,
    msg: UnsafePointer<UInt8>,
    msgLen: Int,
    outSig: UnsafeMutablePointer<UInt8>,
    sigCap: Int,
    outSigLen: UnsafeMutablePointer<Int>,
    errDomain: UnsafeMutablePointer<Int32>?,
    errCode: UnsafeMutablePointer<Int32>?,
    errUnderlying: UnsafeMutablePointer<Int32>?
) -> Int32 {
    let box = Unmanaged<KeyBox>.fromOpaque(handle).takeUnretainedValue()
    let data = Data(bytes: msg, count: msgLen)
    do {
        let sig = try box.key.signature(for: data)
        let der = sig.derRepresentation
        outSigLen.pointee = der.count
        guard der.count <= sigCap else {
            return -2
        }
        der.copyBytes(to: outSig, count: der.count)
        return 0
    } catch {
        writeError(error, domainOut: errDomain, codeOut: errCode, underlyingOut: errUnderlying)
        return -1
    }
}

@_cdecl("shaman_se_free")
public func shamanSEFree(handle: UnsafeMutableRawPointer) {
    Unmanaged<KeyBox>.fromOpaque(handle).release()
}
