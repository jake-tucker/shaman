import Darwin
import Foundation
import Network
import ShamanCore
import UIKit
import dnssd

// MARK: - DNS-SD TXT & Interface Prefix Helpers

/// Parses raw RFC 6763 length-prefixed DNS-SD TXT record bytes into typed `(key, value)` entries for Rust.
///
/// Swift performs framing alone and never interprets `q` or any other attribute: Rust validates `q=<nonzero u16>` and
/// ignores unknown or malformed hints cleanly.
func parseDnsSdTxtRecord(_ data: Data) -> [LanTxtEntry] {
  var entries: [LanTxtEntry] = []
  var cursor = data.startIndex
  while cursor < data.endIndex {
    let length = Int(data[cursor])
    cursor = data.index(after: cursor)
    if length == 0 {
      continue
    }
    guard let end = data.index(cursor, offsetBy: length, limitedBy: data.endIndex) else {
      break
    }
    let slice = data[cursor..<end]
    cursor = end
    if let equals = slice.firstIndex(of: UInt8(ascii: "=")) {
      let keyBytes = slice[slice.startIndex..<equals]
      guard !keyBytes.isEmpty, let key = String(bytes: keyBytes, encoding: .utf8) else {
        continue
      }
      let valueStart = slice.index(after: equals)
      let value = Data(slice[valueStart..<slice.endIndex])
      entries.append(LanTxtEntry(key: key, value: value))
    } else if let key = String(bytes: slice, encoding: .utf8), !key.isEmpty {
      entries.append(LanTxtEntry(key: key, value: nil))
    }
  }
  return entries
}

/// Computes an IPv4 CIDR prefix length (`1...32`) from a network-order `in_addr` subnet mask, rejecting `/0` and
/// non-contiguous masks.
func ipv4PrefixLength(netmask: in_addr) -> UInt8? {
  let hostMask = UInt32(bigEndian: netmask.s_addr)
  let ones = hostMask.leadingZeroBitCount == 0 ? (~hostMask).leadingZeroBitCount : 0
  guard ones > 0 else { return nil }
  let expected: UInt32 = ones == 32 ? .max : (.max << (32 - ones))
  guard hostMask == expected else { return nil }
  return UInt8(ones)
}

/// Computes an IPv6 CIDR prefix length (`1...128`) from an `in6_addr` subnet mask, rejecting `/0` and non-contiguous
/// masks.
func ipv6PrefixLength(netmask: in6_addr) -> UInt8? {
  let bytes: [UInt8] = withUnsafeBytes(of: netmask) { Array($0) }
  var prefix = 0
  var seenZero = false
  for byte in bytes {
    if seenZero {
      if byte != 0 { return nil }
      continue
    }
    if byte == 0xFF {
      prefix += 8
    } else {
      let ones = (~byte).leadingZeroBitCount
      let expected: UInt8 = ones == 0 ? 0 : (0xFF << (8 - ones))
      guard byte == expected else { return nil }
      prefix += ones
      seenZero = true
    }
  }
  guard prefix > 0, prefix <= 128 else { return nil }
  return UInt8(prefix)
}

private func canonicalIPString(from sockaddr: UnsafePointer<sockaddr>) -> String? {
  switch Int32(sockaddr.pointee.sa_family) {
  case AF_INET:
    return sockaddr.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { sin in
      var addr = sin.pointee.sin_addr
      var buffer = [CChar](repeating: 0, count: Int(INET_ADDRSTRLEN))
      guard inet_ntop(AF_INET, &addr, &buffer, socklen_t(INET_ADDRSTRLEN)) != nil else {
        return nil
      }
      return String(decoding: buffer.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }
  case AF_INET6:
    return sockaddr.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { sin6 in
      var addr = sin6.pointee.sin6_addr
      var buffer = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
      guard inet_ntop(AF_INET6, &addr, &buffer, socklen_t(INET6_ADDRSTRLEN)) != nil else {
        return nil
      }
      return String(decoding: buffer.prefix { $0 != 0 }.map { UInt8(bitPattern: $0) }, as: UTF8.self)
    }
  default:
    return nil
  }
}

// MARK: - Injectable Seams

/// Provides on-link subnet prefixes for a receiving OS interface so Rust can verify strict route confinement.
protocol InterfacePrefixProvider: Sendable {
  func interface(index: UInt32, name: String) -> LanInterface
}

/// Reads live on-link IPv4 and IPv6 subnet prefixes for an interface via `getifaddrs`.
struct SystemInterfacePrefixProvider: InterfacePrefixProvider {
  func interface(index: UInt32, name: String) -> LanInterface {
    guard index != 0 else {
      return LanInterface(index: 0, name: name, onLinkPrefixes: [])
    }
    var pointer: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&pointer) == 0, let first = pointer else {
      return LanInterface(index: index, name: name, onLinkPrefixes: [])
    }
    defer { freeifaddrs(first) }

    var resolvedName = name
    var prefixes: [LanInterfacePrefix] = []
    var current: UnsafeMutablePointer<ifaddrs>? = first
    while let entry = current {
      let item = entry.pointee
      current = item.ifa_next
      guard (Int32(item.ifa_flags) & IFF_UP) != 0, let rawName = item.ifa_name else {
        continue
      }
      let entryIndex = if_nametoindex(rawName)
      guard entryIndex == index else { continue }
      if resolvedName.isEmpty {
        resolvedName = String(cString: rawName)
      }
      guard let addrPtr = item.ifa_addr, let maskPtr = item.ifa_netmask else {
        continue
      }
      switch Int32(addrPtr.pointee.sa_family) {
      case AF_INET:
        guard let ip = canonicalIPString(from: addrPtr) else { continue }
        let maskLen = maskPtr.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { sin in
          ipv4PrefixLength(netmask: sin.pointee.sin_addr)
        }
        if let maskLen {
          prefixes.append(LanInterfacePrefix(address: ip, prefixLen: maskLen))
        }
      case AF_INET6:
        guard let ip = canonicalIPString(from: addrPtr) else { continue }
        let maskLen = maskPtr.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { sin6 in
          ipv6PrefixLength(netmask: sin6.pointee.sin6_addr)
        }
        if let maskLen {
          prefixes.append(LanInterfacePrefix(address: ip, prefixLen: maskLen))
        }
      default:
        continue
      }
    }
    return LanInterface(index: index, name: resolvedName, onLinkPrefixes: prefixes)
  }
}

/// One typed event delivered by a Bonjour browser for a specific `browseGeneration`.
enum BonjourBrowseEvent: Sendable, Equatable {
  case ready
  case policyDenied
  case added(instanceName: String, serviceType: String, domain: String, interfaceIndex: UInt32, interfaceName: String)
  case removed(instanceName: String, interfaceIndex: UInt32)
  case failed
}

/// Handle to one running Bonjour browser (`NWBrowser` in production, fake in tests).
protocol BonjourBrowserHandle: AnyObject, Sendable {
  func cancel()
}

/// Creates a single foreground Bonjour browser for `_shaman._tcp`.
protocol BonjourBrowserFactory: Sendable {
  func start(
    serviceType: String,
    browseGeneration: UInt64,
    onEvent: @escaping @Sendable (UInt64, BonjourBrowseEvent) -> Void
  ) -> any BonjourBrowserHandle
}

/// Production `NWBrowser` handle.
private final class SystemBonjourBrowserHandle: BonjourBrowserHandle, @unchecked Sendable {
  private let browser: NWBrowser

  init(browser: NWBrowser) {
    self.browser = browser
  }

  func cancel() {
    browser.cancel()
  }
}

/// Production factory backed by Apple's `NWBrowser`.
struct SystemBonjourBrowserFactory: BonjourBrowserFactory {
  func start(
    serviceType: String,
    browseGeneration: UInt64,
    onEvent: @escaping @Sendable (UInt64, BonjourBrowseEvent) -> Void
  ) -> any BonjourBrowserHandle {
    let parameters = NWParameters()
    parameters.includePeerToPeer = false
    let browser = NWBrowser(for: .bonjour(type: serviceType, domain: "local."), using: parameters)
    let queue = DispatchQueue(label: "com.jaketucker.shaman.bonjour-browser")

    browser.stateUpdateHandler = { state in
      switch state {
      case .ready:
        onEvent(browseGeneration, .ready)
      case .waiting(let error):
        if Self.isPolicyDenied(error) {
          onEvent(browseGeneration, .policyDenied)
        }
      case .failed(let error):
        if Self.isPolicyDenied(error) {
          onEvent(browseGeneration, .policyDenied)
        } else {
          onEvent(browseGeneration, .failed)
        }
      case .setup, .cancelled:
        break
      @unknown default:
        break
      }
    }

    browser.browseResultsChangedHandler = { _, changes in
      for change in changes {
        switch change {
        case .added(let result):
          Self.emitAdded(result, browseGeneration: browseGeneration, onEvent: onEvent)
        case .removed(let result):
          Self.emitRemoved(result, browseGeneration: browseGeneration, onEvent: onEvent)
        case .changed(let old, let new, flags: _):
          let oldKeys = Set(Self.interfaces(of: old).map(\.index))
          let newIfaces = Self.interfaces(of: new)
          let newKeys = Set(newIfaces.map(\.index))
          if case .service(let name, _, _, _) = old.endpoint {
            for removedIndex in oldKeys.subtracting(newKeys) {
              onEvent(browseGeneration, .removed(instanceName: name, interfaceIndex: UInt32(removedIndex)))
            }
          }
          Self.emitAdded(new, browseGeneration: browseGeneration, onEvent: onEvent)
        case .identical:
          break
        @unknown default:
          break
        }
      }
    }

    browser.start(queue: queue)
    return SystemBonjourBrowserHandle(browser: browser)
  }

  private static func isPolicyDenied(_ error: NWError) -> Bool {
    if case .dns(let code) = error {
      return code == DNSServiceErrorType(kDNSServiceErr_PolicyDenied)
    }
    return false
  }

  private static func interfaces(of result: NWBrowser.Result) -> [NWInterface] {
    if case .service(_, _, _, let endpointInterface) = result.endpoint, let endpointInterface {
      return [endpointInterface]
    }
    return result.interfaces
  }

  private static func emitAdded(
    _ result: NWBrowser.Result,
    browseGeneration: UInt64,
    onEvent: @escaping @Sendable (UInt64, BonjourBrowseEvent) -> Void
  ) {
    guard case .service(let name, let type, let domain, _) = result.endpoint else { return }
    let ifaces = interfaces(of: result)
    if ifaces.isEmpty {
      onEvent(
        browseGeneration,
        .added(instanceName: name, serviceType: type, domain: domain, interfaceIndex: 0, interfaceName: ""))
      return
    }
    for iface in ifaces {
      onEvent(
        browseGeneration,
        .added(
          instanceName: name, serviceType: type, domain: domain, interfaceIndex: UInt32(iface.index),
          interfaceName: iface.name))
    }
  }

  private static func emitRemoved(
    _ result: NWBrowser.Result,
    browseGeneration: UInt64,
    onEvent: @escaping @Sendable (UInt64, BonjourBrowseEvent) -> Void
  ) {
    guard case .service(let name, _, _, _) = result.endpoint else { return }
    for iface in interfaces(of: result) {
      onEvent(browseGeneration, .removed(instanceName: name, interfaceIndex: UInt32(iface.index)))
    }
  }
}

/// Typed resolution result returned by interface-pinned `DNSServiceResolve` + `DNSServiceGetAddrInfo`.
struct BonjourResolutionOutput: Sendable, Equatable {
  let tcpPort: UInt16
  let txtRecords: [LanTxtEntry]
  let addresses: [String]
  let ttlSeconds: UInt32
}

/// Failure resolving a Rust-matched Bonjour instance on its receiving interface.
enum BonjourResolveFailure: Error, Sendable, Equatable {
  case policyDenied
  case cancelled
  case timedOut
  case failed(Int32)
}

/// Resolves a Rust-matched Bonjour instance strictly on `interfaceIndex`.
protocol BonjourServiceResolver: Sendable {
  func resolve(
    instanceName: String,
    serviceType: String,
    domain: String,
    interfaceIndex: UInt32
  ) async throws(BonjourResolveFailure) -> BonjourResolutionOutput
}

/// Production interface-pinned resolver built on Apple's `DNSServiceResolve` and `DNSServiceGetAddrInfo`.
struct SystemBonjourServiceResolver: BonjourServiceResolver {
  let stepTimeout: DispatchTimeInterval

  init(stepTimeout: DispatchTimeInterval = .seconds(2)) {
    self.stepTimeout = stepTimeout
  }

  func resolve(
    instanceName: String,
    serviceType: String,
    domain: String,
    interfaceIndex: UInt32
  ) async throws(BonjourResolveFailure) -> BonjourResolutionOutput {
    guard interfaceIndex != 0 else {
      throw .failed(Int32(kDNSServiceErr_BadParam))
    }
    let srv = try await resolveSrv(
      instanceName: instanceName, serviceType: serviceType, domain: domain, interfaceIndex: interfaceIndex)
    let addr = try await resolveAddresses(hostTarget: srv.hostTarget, interfaceIndex: interfaceIndex)
    return BonjourResolutionOutput(
      tcpPort: srv.tcpPort,
      txtRecords: srv.txtRecords,
      addresses: addr.addresses,
      ttlSeconds: addr.ttlSeconds)
  }

  private struct SrvResult: Sendable {
    let hostTarget: String
    let tcpPort: UInt16
    let txtRecords: [LanTxtEntry]
  }

  private struct AddrResult: Sendable {
    let addresses: [String]
    let ttlSeconds: UInt32
  }

  private final class SrvStepBox: @unchecked Sendable {
    let queue: DispatchQueue
    var serviceRef: DNSServiceRef?
    var timeoutWork: DispatchWorkItem?
    var continuation: CheckedContinuation<SrvResult, any Error>?
    var finished = false
    var retainedSelf: Unmanaged<SrvStepBox>?

    init(queue: DispatchQueue) {
      self.queue = queue
    }

    func finish(_ result: Result<SrvResult, BonjourResolveFailure>) {
      dispatchPrecondition(condition: .onQueue(queue))
      guard !finished else { return }
      finished = true
      timeoutWork?.cancel()
      timeoutWork = nil
      if let ref = serviceRef {
        serviceRef = nil
        DNSServiceRefDeallocate(ref)
      }
      if let retained = retainedSelf {
        retainedSelf = nil
        retained.release()
      }
      if let cont = continuation {
        continuation = nil
        switch result {
        case .success(let value): cont.resume(returning: value)
        case .failure(let error): cont.resume(throwing: error)
        }
      }
    }
  }

  private final class AddrStepBox: @unchecked Sendable {
    let queue: DispatchQueue
    var serviceRef: DNSServiceRef?
    var timeoutWork: DispatchWorkItem?
    var continuation: CheckedContinuation<AddrResult, any Error>?
    var addresses: [String] = []
    var minTtl: UInt32?
    var finished = false
    var retainedSelf: Unmanaged<AddrStepBox>?

    init(queue: DispatchQueue) {
      self.queue = queue
    }

    func finish(_ result: Result<AddrResult, BonjourResolveFailure>) {
      dispatchPrecondition(condition: .onQueue(queue))
      guard !finished else { return }
      finished = true
      timeoutWork?.cancel()
      timeoutWork = nil
      if let ref = serviceRef {
        serviceRef = nil
        DNSServiceRefDeallocate(ref)
      }
      if let retained = retainedSelf {
        retainedSelf = nil
        retained.release()
      }
      if let cont = continuation {
        continuation = nil
        switch result {
        case .success(let value): cont.resume(returning: value)
        case .failure(let error): cont.resume(throwing: error)
        }
      }
    }
  }

  private func resolveSrv(
    instanceName: String,
    serviceType: String,
    domain: String,
    interfaceIndex: UInt32
  ) async throws(BonjourResolveFailure) -> SrvResult {
    let queue = DispatchQueue(label: "com.jaketucker.shaman.bonjour-resolve-srv")
    let box = SrvStepBox(queue: queue)
    let timeout = stepTimeout

    do {
      return try await withTaskCancellationHandler {
        try await withCheckedThrowingContinuation { continuation in
          queue.async {
            if box.finished {
              continuation.resume(throwing: BonjourResolveFailure.cancelled)
              return
            }
            box.continuation = continuation
            let retained = Unmanaged.passRetained(box)
            box.retainedSelf = retained

            var ref: DNSServiceRef?
            let err = DNSServiceResolve(
              &ref,
              0,
              interfaceIndex,
              instanceName,
              serviceType,
              domain,
              { _, _, _, errorCode, _, hostTarget, port, txtLen, txtRecord, context in
                guard let context else { return }
                let step = Unmanaged<SrvStepBox>.fromOpaque(context).takeUnretainedValue()
                if errorCode != kDNSServiceErr_NoError {
                  if errorCode == DNSServiceErrorType(kDNSServiceErr_PolicyDenied) {
                    step.finish(.failure(.policyDenied))
                  } else {
                    step.finish(.failure(.failed(errorCode)))
                  }
                  return
                }
                let host = hostTarget.map { String(cString: $0) } ?? ""
                // DNSServiceResolve delivers port in network byte order (big-endian).
                let tcpPort = UInt16(bigEndian: port)
                let txtData = txtRecord.map { Data(bytes: $0, count: Int(txtLen)) } ?? Data()
                let txtEntries = parseDnsSdTxtRecord(txtData)
                step.finish(.success(SrvResult(hostTarget: host, tcpPort: tcpPort, txtRecords: txtEntries)))
              },
              retained.toOpaque())

            guard err == kDNSServiceErr_NoError, let created = ref else {
              if err == DNSServiceErrorType(kDNSServiceErr_PolicyDenied) {
                box.finish(.failure(.policyDenied))
              } else {
                box.finish(.failure(.failed(err)))
              }
              return
            }
            box.serviceRef = created
            let queueErr = DNSServiceSetDispatchQueue(created, queue)
            guard queueErr == kDNSServiceErr_NoError else {
              box.finish(.failure(.failed(queueErr)))
              return
            }
            let work = DispatchWorkItem {
              box.finish(.failure(.timedOut))
            }
            box.timeoutWork = work
            queue.asyncAfter(deadline: .now() + timeout, execute: work)
          }
        }
      } onCancel: {
        queue.async {
          box.finish(.failure(.cancelled))
        }
      }
    } catch let error as BonjourResolveFailure {
      throw error
    } catch {
      throw .failed(Int32(kDNSServiceErr_Unknown))
    }
  }

  private func resolveAddresses(
    hostTarget: String,
    interfaceIndex: UInt32
  ) async throws(BonjourResolveFailure) -> AddrResult {
    let queue = DispatchQueue(label: "com.jaketucker.shaman.bonjour-resolve-addr")
    let box = AddrStepBox(queue: queue)
    let timeout = stepTimeout

    do {
      return try await withTaskCancellationHandler {
        try await withCheckedThrowingContinuation { continuation in
          queue.async {
            if box.finished {
              continuation.resume(throwing: BonjourResolveFailure.cancelled)
              return
            }
            box.continuation = continuation
            let retained = Unmanaged.passRetained(box)
            box.retainedSelf = retained

            var ref: DNSServiceRef?
            let protocols = DNSServiceProtocol(kDNSServiceProtocol_IPv4 | kDNSServiceProtocol_IPv6)
            let err = DNSServiceGetAddrInfo(
              &ref,
              0,
              interfaceIndex,
              protocols,
              hostTarget,
              { _, flags, _, errorCode, _, address, ttl, context in
                guard let context else { return }
                let step = Unmanaged<AddrStepBox>.fromOpaque(context).takeUnretainedValue()
                if errorCode != kDNSServiceErr_NoError {
                  if errorCode == DNSServiceErrorType(kDNSServiceErr_PolicyDenied) {
                    step.finish(.failure(.policyDenied))
                  } else {
                    step.finish(.failure(.failed(errorCode)))
                  }
                  return
                }
                if (flags & DNSServiceFlags(kDNSServiceFlagsAdd)) != 0, let address,
                  let ip = canonicalIPString(from: address)
                {
                  if !step.addresses.contains(ip) {
                    step.addresses.append(ip)
                  }
                  if ttl > 0 {
                    step.minTtl = step.minTtl.map { min($0, ttl) } ?? ttl
                  }
                }
                let moreComing = (flags & DNSServiceFlags(kDNSServiceFlagsMoreComing)) != 0
                if !moreComing {
                  step.finish(.success(AddrResult(addresses: step.addresses, ttlSeconds: step.minTtl ?? 120)))
                }
              },
              retained.toOpaque())

            guard err == kDNSServiceErr_NoError, let created = ref else {
              if err == DNSServiceErrorType(kDNSServiceErr_PolicyDenied) {
                box.finish(.failure(.policyDenied))
              } else {
                box.finish(.failure(.failed(err)))
              }
              return
            }
            box.serviceRef = created
            let queueErr = DNSServiceSetDispatchQueue(created, queue)
            guard queueErr == kDNSServiceErr_NoError else {
              box.finish(.failure(.failed(queueErr)))
              return
            }
            let work = DispatchWorkItem {
              if !box.addresses.isEmpty {
                box.finish(.success(AddrResult(addresses: box.addresses, ttlSeconds: box.minTtl ?? 120)))
              } else {
                box.finish(.failure(.timedOut))
              }
            }
            box.timeoutWork = work
            queue.asyncAfter(deadline: .now() + timeout, execute: work)
          }
        }
      } onCancel: {
        queue.async {
          box.finish(.failure(.cancelled))
        }
      }
    } catch let error as BonjourResolveFailure {
      throw error
    } catch {
      throw .failed(Int32(kDNSServiceErr_Unknown))
    }
  }
}

// MARK: - Wake Observation

/// Observes system wake / protected-data-available signals (including same-address wake) on iOS.
enum SystemWake {
  static func events(center: NotificationCenter = .default) -> AsyncStream<Void> {
    AsyncStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
      let observer = center.addObserver(
        forName: UIApplication.protectedDataDidBecomeAvailableNotification, object: nil, queue: nil
      ) { _ in
        continuation.yield(())
      }
      nonisolated(unsafe) let token = observer
      continuation.onTermination = { _ in
        center.removeObserver(token)
      }
    }
  }
}

// MARK: - Single Shared Foreground Bonjour Coordinator

/// Owns the single shared foreground Bonjour `NWBrowser` and interface-pinned resolution tasks across all windows of
/// the app (Spec #1168 Phase 1, ADR-0120, #1175).
///
/// Rust decides WHEN to browse (`LanDiscoveryDirective`), WHICH instances match paired Remotes' private secrets
/// (`matchLanDiscoveryInstance`), and WHETHER resolved ports/TXT/addresses pass on-link confinement and proxy checks
/// (`reportLanDiscoveryResolved`). Swift never holds secrets and never shows an unpaired-device picker.
@MainActor
final class LanDiscoveryCoordinator {
  private struct ResolveKey: Hashable {
    let instanceLower: String
    let interfaceIndex: UInt32
  }

  private struct ActiveBrowser {
    let generation: UInt64
    let serviceType: String
    let handle: any BonjourBrowserHandle
  }

  private let browserFactory: any BonjourBrowserFactory
  private let resolver: any BonjourServiceResolver
  private let prefixProvider: any InterfacePrefixProvider

  private var core: (any DeviceCore)?
  private var directiveTask: Task<Void, Never>?
  private var activeBrowser: ActiveBrowser?
  private var inFlightResolves: [ResolveKey: (generation: UInt64, task: Task<Void, Never>)] = [:]
  private(set) var lastDirective: LanDiscoveryDirective?

  init(
    browserFactory: any BonjourBrowserFactory = SystemBonjourBrowserFactory(),
    resolver: any BonjourServiceResolver = SystemBonjourServiceResolver(),
    prefixProvider: any InterfacePrefixProvider = SystemInterfacePrefixProvider()
  ) {
    self.browserFactory = browserFactory
    self.resolver = resolver
    self.prefixProvider = prefixProvider
  }

  var isBrowsing: Bool {
    activeBrowser != nil
  }

  var activeGeneration: UInt64? {
    activeBrowser?.generation
  }

  var inFlightResolveCount: Int {
    inFlightResolves.count
  }

  /// Follows authoritative directives from `core` until `stop()` or deallocation.
  func follow(_ core: any DeviceCore) {
    stop()
    self.core = core
    apply(core.lanDiscoveryDirective())
    directiveTask = Task { [weak self] in
      for await directive in core.lanDiscoveryDirectives() {
        guard !Task.isCancelled, let self else { break }
        self.apply(directive)
      }
    }
  }

  /// Runs directive observation for `core` until the enclosing task is cancelled, cleaning up the browser and all
  /// in-flight interface-pinned resolutions on exit.
  func run(following core: any DeviceCore) async {
    stop()
    self.core = core
    apply(core.lanDiscoveryDirective())
    defer {
      stopBrowserAndResolves()
      self.core = nil
    }
    for await directive in core.lanDiscoveryDirectives() {
      guard !Task.isCancelled else { break }
      apply(directive)
    }
  }

  /// Stops the active browser, cancels all in-flight interface-pinned resolutions, and ends directive observation.
  func stop() {
    directiveTask?.cancel()
    directiveTask = nil
    stopBrowserAndResolves()
    core = nil
  }

  /// Applies one authoritative `LanDiscoveryDirective` from Rust.
  func apply(_ directive: LanDiscoveryDirective) {
    lastDirective = directive
    guard directive.shouldBrowse else {
      stopBrowserAndResolves()
      return
    }
    if let active = activeBrowser,
      active.generation == directive.browseGeneration,
      active.serviceType == directive.serviceType
    {
      // Already running the single shared browser for this exact generation.
      return
    }
    stopBrowserAndResolves()
    let handle = browserFactory.start(
      serviceType: directive.serviceType,
      browseGeneration: directive.browseGeneration
    ) { [weak self] generation, event in
      Task { @MainActor [weak self] in
        self?.handleBrowseEvent(event, generation: generation)
      }
    }
    activeBrowser = ActiveBrowser(
      generation: directive.browseGeneration,
      serviceType: directive.serviceType,
      handle: handle)
  }

  /// Processes one browser event on the MainActor, strictly fencing stale generations.
  func handleBrowseEvent(_ event: BonjourBrowseEvent, generation: UInt64) {
    guard let core, let active = activeBrowser, active.generation == generation else {
      // Stale callback from a superseded generation or stopped browser: drop silently.
      return
    }

    switch event {
    case .ready:
      if lastDirective?.permission == .unknown {
        let updated = core.reportLanDiscoveryPermission(.allowed)
        apply(updated)
      }
    case .policyDenied:
      stopBrowserAndResolves()
      let updated = core.reportLanDiscoveryPermission(.denied)
      apply(updated)
    case .failed:
      stopBrowserAndResolves()
    case .removed(let instanceName, let interfaceIndex):
      let key = ResolveKey(instanceLower: instanceName.lowercased(), interfaceIndex: interfaceIndex)
      inFlightResolves.removeValue(forKey: key)?.task.cancel()
      _ = core.reportLanDiscoveryRemoved(
        instanceName: instanceName, interfaceIndex: interfaceIndex, browseGeneration: generation)
    case .added(let instanceName, let serviceType, let domain, let interfaceIndex, let interfaceName):
      // Match in Rust BEFORE spending any DNSServiceResolve or DNSServiceGetAddrInfo query.
      let decision = core.matchLanDiscoveryInstance(
        instanceName: instanceName,
        interfaceIndex: interfaceIndex,
        interfaceName: interfaceName,
        browseGeneration: generation)
      guard decision == .match else {
        return
      }
      startResolve(
        core: core,
        instanceName: instanceName,
        serviceType: serviceType,
        domain: domain,
        interfaceIndex: interfaceIndex,
        interfaceName: interfaceName,
        generation: generation)
    }
  }

  private func startResolve(
    core: any DeviceCore,
    instanceName: String,
    serviceType: String,
    domain: String,
    interfaceIndex: UInt32,
    interfaceName: String,
    generation: UInt64
  ) {
    let key = ResolveKey(instanceLower: instanceName.lowercased(), interfaceIndex: interfaceIndex)
    if let existing = inFlightResolves[key], existing.generation == generation {
      return
    }
    inFlightResolves.removeValue(forKey: key)?.task.cancel()

    let resolver = self.resolver
    let prefixProvider = self.prefixProvider
    let task = Task { [weak self] in
      defer {
        Task { @MainActor [weak self] in
          if let self, self.inFlightResolves[key]?.generation == generation {
            self.inFlightResolves.removeValue(forKey: key)
          }
        }
      }
      do {
        let output = try await resolver.resolve(
          instanceName: instanceName,
          serviceType: serviceType,
          domain: domain,
          interfaceIndex: interfaceIndex)
        guard !Task.isCancelled else { return }
        let interfaceInfo = prefixProvider.interface(index: interfaceIndex, name: interfaceName)
        await MainActor.run { [weak self] in
          guard let self, let active = self.activeBrowser, active.generation == generation else {
            return
          }
          let resolved = LanResolvedService(
            instanceName: instanceName,
            tcpPort: output.tcpPort,
            txtRecords: output.txtRecords,
            addresses: output.addresses,
            interface: interfaceInfo,
            ttlSeconds: output.ttlSeconds,
            browseGeneration: generation)
          _ = core.reportLanDiscoveryResolved(resolved)
        }
      } catch BonjourResolveFailure.policyDenied {
        await MainActor.run { [weak self] in
          guard let self, let active = self.activeBrowser, active.generation == generation else {
            return
          }
          self.stopBrowserAndResolves()
          let updated = core.reportLanDiscoveryPermission(.denied)
          self.apply(updated)
        }
      } catch {
        // Cancelled, timed out, or transient resolution error: drop without retry loop.
      }
    }
    inFlightResolves[key] = (generation: generation, task: task)
  }

  private func stopBrowserAndResolves() {
    if let active = activeBrowser {
      activeBrowser = nil
      active.handle.cancel()
    }
    let pending = inFlightResolves
    inFlightResolves.removeAll()
    for (_, entry) in pending {
      entry.task.cancel()
    }
  }
}
