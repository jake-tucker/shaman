import Darwin
import Foundation
import Network
import ShamanCore
import SwiftUI
import Synchronization
import Testing
import dnssd

@testable import ShamanUI

// MARK: - Deterministic Simulator Doubles

private final class FakeBrowserHandle: BonjourBrowserHandle {
  let browseGeneration: UInt64
  let serviceType: String
  let cancelled = Atomic<Bool>(false)
  private let onEvent: @Sendable (UInt64, BonjourBrowseEvent) -> Void

  init(
    browseGeneration: UInt64,
    serviceType: String,
    onEvent: @escaping @Sendable (UInt64, BonjourBrowseEvent) -> Void
  ) {
    self.browseGeneration = browseGeneration
    self.serviceType = serviceType
    self.onEvent = onEvent
  }

  func emit(_ event: BonjourBrowseEvent) {
    onEvent(browseGeneration, event)
  }

  var isCancelled: Bool {
    cancelled.load(ordering: .acquiring)
  }

  func cancel() {
    cancelled.store(true, ordering: .releasing)
  }
}

private final class FakeBrowserFactory: BonjourBrowserFactory {
  let handles = Mutex<[FakeBrowserHandle]>([])

  var startCount: Int {
    handles.withLock { $0.count }
  }

  var activeHandles: [FakeBrowserHandle] {
    handles.withLock { $0.filter { !$0.cancelled.load(ordering: .acquiring) } }
  }

  var latest: FakeBrowserHandle? {
    handles.withLock { $0.last }
  }

  func start(
    serviceType: String,
    browseGeneration: UInt64,
    onEvent: @escaping @Sendable (UInt64, BonjourBrowseEvent) -> Void
  ) -> any BonjourBrowserHandle {
    let handle = FakeBrowserHandle(
      browseGeneration: browseGeneration,
      serviceType: serviceType,
      onEvent: onEvent)
    handles.withLock { $0.append(handle) }
    return handle
  }
}

private struct ResolveRequest: Sendable, Equatable {
  let instanceName: String
  let serviceType: String
  let domain: String
  let interfaceIndex: UInt32
}

private final class FakeServiceResolver: BonjourServiceResolver {
  enum Mode: Sendable {
    case immediate(Result<BonjourResolutionOutput, BonjourResolveFailure>)
    case sequence([Result<BonjourResolutionOutput, BonjourResolveFailure>])
    case suspended
  }

  let requests = Mutex<[ResolveRequest]>([])
  let cancelledCount = Atomic<Int>(0)
  let mode: Mutex<Mode>
  private let pendingContinuations = Mutex<[CheckedContinuation<BonjourResolutionOutput, any Error>]>([])

  init(
    _ mode: Mode = .immediate(
      .success(BonjourResolutionOutput(tcpPort: 8443, txtRecords: [], addresses: ["192.168.10.55"], ttlSeconds: 120)))
  ) {
    self.mode = Mutex(mode)
  }

  func setMode(_ next: Mode) {
    mode.withLock { $0 = next }
  }

  func resolve(
    instanceName: String,
    serviceType: String,
    domain: String,
    interfaceIndex: UInt32
  ) async throws(BonjourResolveFailure) -> BonjourResolutionOutput {
    requests.withLock {
      $0.append(
        ResolveRequest(
          instanceName: instanceName,
          serviceType: serviceType,
          domain: domain,
          interfaceIndex: interfaceIndex))
    }
    let nextResult: Result<BonjourResolutionOutput, BonjourResolveFailure>? = mode.withLock { current in
      switch current {
      case .immediate(let result):
        return result
      case .sequence(var results):
        guard !results.isEmpty else {
          return .failure(.timedOut)
        }
        let head = results.removeFirst()
        current = .sequence(results)
        return head
      case .suspended:
        return nil
      }
    }
    if let nextResult {
      switch nextResult {
      case .success(let output): return output
      case .failure(let failure): throw failure
      }
    }
    do {
      return try await withTaskCancellationHandler {
        try await withCheckedThrowingContinuation { continuation in
          pendingContinuations.withLock { $0.append(continuation) }
        }
      } onCancel: {
        self.cancelledCount.add(1, ordering: .relaxed)
        let toCancel = self.pendingContinuations.withLock {
          list -> [CheckedContinuation<BonjourResolutionOutput, any Error>] in
          defer { list.removeAll() }
          return list
        }
        for cont in toCancel {
          cont.resume(throwing: BonjourResolveFailure.cancelled)
        }
      }
    } catch let error as BonjourResolveFailure {
      throw error
    } catch {
      throw .cancelled
    }
  }
}

private final class FakeInterfacePrefixProvider: InterfacePrefixProvider {
  let table: Mutex<[UInt32: LanInterface]>

  init(_ interfaces: [UInt32: LanInterface]) {
    self.table = Mutex(interfaces)
  }

  func interface(index: UInt32, name: String) -> LanInterface {
    table.withLock { $0[index] } ?? LanInterface(index: index, name: name, onLinkPrefixes: [])
  }
}

// MARK: - Helpers

private func until(_ condition: @MainActor () -> Bool) async throws {
  for _ in 0..<250 where !(await condition()) {
    try await Task.sleep(for: .milliseconds(10))
  }
  #expect(await condition())
}

/// Deterministic Vector 1 from `crates/shaman-pairing/src/discovery.rs` (zero real secrets).
private enum SyntheticVector1 {
  static let secretBytes: [UInt8] = (0..<32).map { UInt8(($0 * 7 + 1) & 0xFF) }
  static let pinBytes: [UInt8] = (0..<32).map { UInt8((0xA0 + $0) & 0xFF) }
  static let instanceLower = "caireeyuculbogazdinryhi6d4-yyqcs6irafeobvktu6wg45fp7u"

  static var pinHex: String {
    pinBytes.map { String(format: "%02x", $0) }.joined()
  }

  static var secretBase64Url: String {
    Data(secretBytes).base64EncodedString()
      .replacingOccurrences(of: "+", with: "-")
      .replacingOccurrences(of: "/", with: "_")
      .replacingOccurrences(of: "=", with: "")
  }
}

// MARK: - Pure Parsing, Dual-Family Collection & Classification Tests

@Suite struct LanDiscoveryHelpersTests {
  @Test func dnsSdTxtRecordParserHandlesEmptyKeysValuesAndTruncatedInput() {
    #expect(parseDnsSdTxtRecord(Data()).isEmpty)

    // RFC 6763 length-prefixed: "q=54321", "flag", "other=abc", empty 0-length entry, binary value.
    var raw = Data()
    for item in ["q=54321", "flag", "other=abc"] {
      let bytes = Data(item.utf8)
      raw.append(UInt8(bytes.count))
      raw.append(bytes)
    }
    raw.append(0)
    let binaryEntry = Data("bin=".utf8) + Data([0xFF, 0x00, 0xFE])
    raw.append(UInt8(binaryEntry.count))
    raw.append(binaryEntry)

    let parsed = parseDnsSdTxtRecord(raw)
    #expect(parsed.count == 4)
    #expect(parsed[0] == LanTxtEntry(key: "q", value: Data("54321".utf8)))
    #expect(parsed[1] == LanTxtEntry(key: "flag", value: nil))
    #expect(parsed[2] == LanTxtEntry(key: "other", value: Data("abc".utf8)))
    #expect(parsed[3] == LanTxtEntry(key: "bin", value: Data([0xFF, 0x00, 0xFE])))

    // Truncated trailing entry stops cleanly without crashing.
    let truncated = Data([7]) + Data("q=54321".utf8) + Data([20, UInt8(ascii: "x")])
    #expect(parseDnsSdTxtRecord(truncated) == [LanTxtEntry(key: "q", value: Data("54321".utf8))])
  }

  @Test func ipv4AndIpv6NetmaskPrefixLengthRejectsZeroAndNonContiguousMasks() {
    #expect(ipv4PrefixLength(netmask: in_addr(s_addr: UInt32(0xFFFF_FF00).bigEndian)) == 24)
    #expect(ipv4PrefixLength(netmask: in_addr(s_addr: UInt32(0xFFFF_FFFF).bigEndian)) == 32)
    #expect(ipv4PrefixLength(netmask: in_addr(s_addr: 0)) == nil)
    #expect(ipv4PrefixLength(netmask: in_addr(s_addr: UInt32(0xFF00_FF00).bigEndian)) == nil)

    var v6Slash64 = in6_addr()
    withUnsafeMutableBytes(of: &v6Slash64) { buf in
      for i in 0..<8 { buf[i] = 0xFF }
    }
    #expect(ipv6PrefixLength(netmask: v6Slash64) == 64)

    let v6Zero = in6_addr()
    #expect(ipv6PrefixLength(netmask: v6Zero) == nil)

    var v6NonContiguous = in6_addr()
    withUnsafeMutableBytes(of: &v6NonContiguous) { buf in
      buf[0] = 0xFF
      buf[2] = 0xFF
    }
    #expect(ipv6PrefixLength(netmask: v6NonContiguous) == nil)
  }

  @Test func vpnInterfaceDetectionIdentifiesTunnelInterfaces() {
    #expect(NetworkPath.isVpnInterface(name: "utun4", type: .other))
    #expect(NetworkPath.isVpnInterface(name: "utun0", type: .wifi))
    #expect(NetworkPath.isVpnInterface(name: "ipsec0", type: .cellular))
    #expect(NetworkPath.isVpnInterface(name: "wg0", type: .wiredEthernet))
    #expect(!NetworkPath.isVpnInterface(name: "en0", type: .wifi))
    #expect(!NetworkPath.isVpnInterface(name: "pdp_ip0", type: .cellular))
  }

  @Test func dualFamilyCollectorWaitsForSecondFamilyAfterFirstMoreComingFalse() {
    var collector = DualFamilyAddressCollector()
    let noError = DNSServiceErrorType(kDNSServiceErr_NoError)

    // IPv4 arrives first with moreComing = false (e.g. off-link IPv4) -> starts grace timer rather than stopping!
    let step1 = collector.record(
      errorCode: noError,
      isAdd: true,
      moreComing: false,
      family: .ipv4,
      ip: "10.99.0.1",
      ttl: 120)
    #expect(step1 == .startGraceTimer)

    // IPv6 arrives ~50 ms later with an on-link address and moreComing = false -> finishes immediately with BOTH!
    let step2 = collector.record(
      errorCode: noError,
      isAdd: true,
      moreComing: false,
      family: .ipv6,
      ip: "fd00:10::55",
      ttl: 90)
    #expect(
      step2
        == DualFamilyStepDecision.finish(
          .success(DualFamilyAddressOutput(addresses: ["10.99.0.1", "fd00:10::55"], ttlSeconds: 90))))
  }

  @Test func dualFamilyCollectorHandlesNoSuchRecordGraceExpiryAndPolicyDenied() {
    let noError = DNSServiceErrorType(kDNSServiceErr_NoError)
    // IPv4 arrives then IPv6 reports NoSuchRecord -> finishes immediately with IPv4.
    var v4Only = DualFamilyAddressCollector()
    #expect(
      v4Only.record(
        errorCode: noError, isAdd: true, moreComing: false, family: .ipv4, ip: "192.168.10.55", ttl: 120)
        == .startGraceTimer)
    #expect(
      v4Only.record(
        errorCode: DNSServiceErrorType(kDNSServiceErr_NoSuchRecord), isAdd: false, moreComing: false, family: .ipv6,
        ip: nil, ttl: 0)
        == .finish(.success(DualFamilyAddressOutput(addresses: ["192.168.10.55"], ttlSeconds: 120))))

    // IPv4-only where IPv6 never arrives -> grace expiry yields IPv4 cleanly.
    var graceOnly = DualFamilyAddressCollector()
    #expect(
      graceOnly.record(
        errorCode: noError, isAdd: true, moreComing: false, family: .ipv4, ip: "192.168.10.55", ttl: 120)
        == .startGraceTimer)
    #expect(graceOnly.onGraceExpired() == DualFamilyAddressOutput(addresses: ["192.168.10.55"], ttlSeconds: 120))

    // PolicyDenied fails immediately.
    var denied = DualFamilyAddressCollector()
    #expect(
      denied.record(
        errorCode: DNSServiceErrorType(kDNSServiceErr_PolicyDenied), isAdd: false, moreComing: false, family: .ipv4,
        ip: nil, ttl: 0) == .finish(.failure(.policyDenied)))
  }
}

// MARK: - Multi-Window, Lifecycle, Wake, VPN, Permission, Retry, and Stale-Callback Tests

private func makePathUpdate(
  generation: UInt64 = 0,
  hasPath: Bool = true,
  interfaceSignature: String = "en0:14:wifi",
  interfaces: [NetworkInterface] = [
    NetworkInterface(index: 14, name: "en0", kind: .wifi, isVpn: false)
  ],
  gateways: [String] = ["192.168.10.1"],
  supportsIpv4: Bool = true,
  supportsIpv6: Bool = true,
  hasVpn: Bool = false,
  isExpensive: Bool = false,
  isConstrained: Bool = false,
  unsatisfiedReason: NetworkUnsatisfiedReason = .none
) -> NetworkPathUpdate {
  NetworkPathUpdate(
    generation: generation,
    hasPath: hasPath,
    interfaceSignature: interfaceSignature,
    interfaces: hasPath ? interfaces : [],
    gateways: hasPath ? gateways : [],
    supportsIpv4: hasPath ? supportsIpv4 : false,
    supportsIpv6: hasPath ? supportsIpv6 : false,
    hasVpn: hasPath ? hasVpn : false,
    isExpensive: isExpensive,
    isConstrained: isConstrained,
    unsatisfiedReason: unsatisfiedReason)
}

@Suite @MainActor struct LanDiscoveryCoordinatorTests {
  @Test func twoWindowsShareOneBrowserAndStopOnlyOnLastBackgroundTransition() async throws {
    let core = FakeCore(.paired)
    core.setFakeMatchedLanInstances([SyntheticVector1.instanceLower])
    let browserFactory = FakeBrowserFactory()
    let resolver = FakeServiceResolver(.suspended)
    let prefixes = FakeInterfacePrefixProvider([
      14: LanInterface(
        index: 14, name: "en0",
        onLinkPrefixes: [LanInterfacePrefix(address: "192.168.10.2", prefixLen: 24)])
    ])
    let coordinator = LanDiscoveryCoordinator(
      browserFactory: browserFactory, resolver: resolver, prefixProvider: prefixes)
    coordinator.follow(core)
    defer { coordinator.stop() }

    let front = Front { change in
      switch change {
      case .came: core.cameToFront()
      case .left: core.leftFront()
      }
    }
    let scene1 = NSObject()
    let scene2 = NSObject()
    let window1 = ObjectIdentifier(scene1)
    let window2 = ObjectIdentifier(scene2)

    // Phase 1 cutover enables LAN discovery by default: foreground window 1
    // starts the single shared NWBrowser immediately.
    front.scene(window1, became: .active)
    try await until { browserFactory.startCount == 1 && coordinator.isBrowsing }
    let firstBrowser = try #require(browserFactory.latest)

    // Second window becomes active -> still the SAME single browser.
    front.scene(window2, became: .active)
    try await Task.sleep(for: .milliseconds(30))
    #expect(browserFactory.startCount == 1)
    #expect(browserFactory.activeHandles.count == 1)

    // Start an in-flight resolve on the matched instance.
    firstBrowser.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower, serviceType: "_shaman._tcp", domain: "local.",
        interfaceIndex: 14, interfaceName: "en0"))
    try await until { resolver.requests.withLock { $0.count } == 1 }

    // Window 1 backgrounds while window 2 stays active -> browser & resolve keep running.
    front.scene(window1, became: .inactive)
    front.scene(window1, became: .background)
    try await Task.sleep(for: .milliseconds(30))
    #expect(browserFactory.startCount == 1)
    #expect(!firstBrowser.isCancelled)
    #expect(resolver.cancelledCount.load(ordering: .acquiring) == 0)

    // System overlay on window 2 (.active -> .inactive -> .active) does NOT restart browser.
    front.scene(window2, became: .inactive)
    front.scene(window2, became: .active)
    try await Task.sleep(for: .milliseconds(30))
    #expect(browserFactory.startCount == 1)
    #expect(!firstBrowser.isCancelled)

    // Last window backgrounds -> browser stops AND in-flight resolve cancels immediately.
    front.scene(window2, became: .inactive)
    front.scene(window2, became: .background)
    try await until {
      !coordinator.isBrowsing
        && firstBrowser.cancelled.load(ordering: .acquiring)
        && resolver.cancelledCount.load(ordering: .acquiring) == 1
    }

    // Genuine return from background -> fresh browser starts with bumped generation.
    front.scene(window1, became: .inactive)
    front.scene(window1, became: .active)
    try await until { browserFactory.startCount == 2 && coordinator.isBrowsing }
    let secondBrowser = try #require(browserFactory.latest)
    #expect(secondBrowser.browseGeneration > firstBrowser.browseGeneration)
  }

  @Test func sameAddressWakeIdenticalPathNoOpVpnChangeAndStaleCallbacks() async throws {
    let core = FakeCore(.paired)
    core.setFakeMatchedLanInstances([SyntheticVector1.instanceLower])
    let browserFactory = FakeBrowserFactory()
    let resolver = FakeServiceResolver()
    let prefixes = FakeInterfacePrefixProvider([
      14: LanInterface(
        index: 14, name: "en0",
        onLinkPrefixes: [LanInterfacePrefix(address: "192.168.10.2", prefixLen: 24)])
    ])
    let coordinator = LanDiscoveryCoordinator(
      browserFactory: browserFactory, resolver: resolver, prefixProvider: prefixes)

    let (pathStream, pathContinuation) = AsyncStream.makeStream(of: NetworkPathUpdate.self)
    let (wakeStream, wakeContinuation) = AsyncStream.makeStream(of: Void.self)
    let follower = AppFollower(
      scenes: NotificationCenter(),
      paths: { pathStream },
      wakes: { wakeStream },
      lanDiscovery: coordinator)
    follower.follow(core, tasks: NoopBackgroundTasks())
    defer {
      pathContinuation.finish()
      wakeContinuation.finish()
      coordinator.stop()
    }

    core.cameToFront()
    _ = core.setLanDiscoveryStagedEnabled(true)
    let wifiUpdate = makePathUpdate(generation: 1)
    pathContinuation.yield(wifiUpdate)
    try await until { browserFactory.startCount == 1 && coordinator.isBrowsing }
    let browser1 = try #require(browserFactory.latest)
    let gen1 = browser1.browseGeneration

    // Identical consecutive NetworkPathUpdate MUST be a no-op (no browser restart, no generation bump).
    pathContinuation.yield(wifiUpdate)
    try await Task.sleep(for: .milliseconds(30))
    #expect(browserFactory.startCount == 1)
    #expect(!browser1.isCancelled)
    #expect(coordinator.activeGeneration == gen1)

    // Same-address wake bumps generation, cancels old browser, and starts a fresh one.
    wakeContinuation.yield(())
    try await until {
      browserFactory.startCount == 2
        && browser1.cancelled.load(ordering: .acquiring)
        && (coordinator.activeGeneration ?? 0) > gen1
    }
    let browser2 = try #require(browserFactory.latest)
    let gen2 = browser2.browseGeneration

    // Stale callback from browser1 (gen1) is completely ignored (zero resolve calls).
    browser1.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower, serviceType: "_shaman._tcp", domain: "local.",
        interfaceIndex: 14, interfaceName: "en0"))
    try await Task.sleep(for: .milliseconds(30))
    #expect(resolver.requests.withLock { $0.isEmpty })

    // VPN toggle while connectivity stays satisfied bumps generation and restarts browser.
    pathContinuation.yield(
      makePathUpdate(
        generation: 2,
        interfaceSignature: "en0:14:wifi,utun3:22:other",
        interfaces: [
          NetworkInterface(index: 14, name: "en0", kind: .wifi, isVpn: false),
          NetworkInterface(index: 22, name: "utun3", kind: .other, isVpn: true),
        ],
        hasVpn: true))
    try await until {
      browserFactory.startCount == 3
        && browser2.cancelled.load(ordering: .acquiring)
        && (coordinator.activeGeneration ?? 0) > gen2
    }
    let browser3 = try #require(browserFactory.latest)

    // Losing network stops browsing immediately.
    pathContinuation.yield(
      makePathUpdate(
        generation: 3, hasPath: false, interfaceSignature: "", unsatisfiedReason: .notAvailable))
    try await until { !coordinator.isBrowsing && browser3.cancelled.load(ordering: .acquiring) }

    // Regaining network restarts with a new generation.
    pathContinuation.yield(makePathUpdate(generation: 4))
    try await until { browserFactory.startCount == 4 && coordinator.isBrowsing }
  }

  @Test func typedPathGenerationFencingVpnLossLowDataModeAndPolicyFailure() async throws {
    let core = FakeCore(.paired)
    core.cameToFront()

    // Baseline satisfied Wi-Fi + VPN at generation 5.
    core.networkPathUpdated(
      makePathUpdate(
        generation: 5,
        interfaceSignature: "en0:14:wifi,utun3:22:other",
        interfaces: [
          NetworkInterface(index: 14, name: "en0", kind: .wifi, isVpn: false),
          NetworkInterface(index: 22, name: "utun3", kind: .other, isVpn: true),
        ],
        hasVpn: true))
    let genAfterBaseline = core.lanDiscoveryDirective().browseGeneration

    // Stale generation (4 < 5) is completely ignored.
    core.networkPathUpdated(makePathUpdate(generation: 4, hasPath: false, interfaceSignature: ""))
    #expect(core.lanDiscoveryDirective().browseGeneration == genAfterBaseline)
    #expect(core.lanDiscoveryDirective().shouldBrowse)

    // VPN loss while still satisfied on en0 bumps generation!
    core.networkPathUpdated(makePathUpdate(generation: 6, hasVpn: false))
    let genAfterVpnLoss = core.lanDiscoveryDirective().browseGeneration
    #expect(genAfterVpnLoss > genAfterBaseline)

    // Low Data Mode toggle alone (`isConstrained: true`) does not falsely tear down browsing.
    core.networkPathUpdated(makePathUpdate(generation: 7, hasVpn: false, isConstrained: true))
    #expect(core.lanDiscoveryDirective().browseGeneration == genAfterVpnLoss)

    // IP family change (IPv4 lost) bumps generation.
    core.networkPathUpdated(
      makePathUpdate(generation: 8, supportsIpv4: false, hasVpn: false, isConstrained: true))
    let genAfterFamily = core.lanDiscoveryDirective().browseGeneration
    #expect(genAfterFamily > genAfterVpnLoss)

    // Policy failure `.localNetworkDenied` marks permission denied and stops browsing.
    core.networkPathUpdated(
      makePathUpdate(
        generation: 9, hasPath: false, interfaceSignature: "", unsatisfiedReason: .localNetworkDenied))
    #expect(core.lanDiscoveryDirective().permission == .denied)
    #expect(!core.lanDiscoveryDirective().shouldBrowse)
  }

  @Test func confirmedPermissionDenialStopsWorkFencesStaleDirectivesAndRecoversAfterReturn() async throws {
    let core = FakeCore(.relayed)
    core.setFakeMatchedLanInstances([SyntheticVector1.instanceLower])
    let browserFactory = FakeBrowserFactory()
    let resolver = FakeServiceResolver(.suspended)
    let prefixes = FakeInterfacePrefixProvider([
      14: LanInterface(
        index: 14, name: "en0",
        onLinkPrefixes: [LanInterfacePrefix(address: "192.168.10.2", prefixLen: 24)])
    ])
    let coordinator = LanDiscoveryCoordinator(
      browserFactory: browserFactory, resolver: resolver, prefixProvider: prefixes)
    coordinator.follow(core)
    defer { coordinator.stop() }

    core.cameToFront()
    _ = core.setLanDiscoveryStagedEnabled(true)
    try await until { browserFactory.startCount == 1 && coordinator.isBrowsing }
    let browser1 = try #require(browserFactory.latest)
    let preDenialDirective = core.lanDiscoveryDirective()

    // `.ready` confirms permission `.allowed` without restarting the active browser.
    browser1.emit(.ready)
    try await until { core.lanDiscoveryDirective().permission == .allowed }
    #expect(browserFactory.startCount == 1)
    #expect(!browser1.isCancelled)

    // Start an in-flight resolve, then simulate iOS reporting `kDNSServiceErr_PolicyDenied`.
    browser1.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower, serviceType: "_shaman._tcp", domain: "local.",
        interfaceIndex: 14, interfaceName: "en0"))
    try await until { resolver.requests.withLock { $0.count } == 1 }

    browser1.emit(.policyDenied)
    try await until {
      !coordinator.isBrowsing
        && browser1.cancelled.load(ordering: .acquiring)
        && resolver.cancelledCount.load(ordering: .acquiring) == 1
        && core.lanDiscoveryDirective().permission == .denied
    }

    // Stale pre-denial directive arriving late MUST NOT restart browsing!
    coordinator.apply(preDenialDirective)
    #expect(!coordinator.isBrowsing)
    #expect(browserFactory.startCount == 1)
    #expect(coordinator.lastDirective?.permission == .denied)

    // No retry loop after denial, and Relay way stays intact.
    try await Task.sleep(for: .milliseconds(50))
    #expect(browserFactory.startCount == 1, "must not spin in a retry loop after denial")

    var serversIter = core.servers().makeAsyncIterator()
    let servers = try #require(await serversIter.next())
    #expect(
      servers.remotes.contains { remote in
        remote.ways.contains { $0.address.contains("relay.example.com") && $0.state == .answering }
      },
      "relay ways keep working when local network permission is denied")

    // Leaving front (e.g. to iOS Settings) and returning resets permission to Unknown and probes anew.
    core.leftFront()
    core.cameToFront()
    try await until { browserFactory.startCount == 2 && coordinator.isBrowsing }
    let browser2 = try #require(browserFactory.latest)
    browser2.emit(.ready)
    try await until { core.lanDiscoveryDirective().permission == .allowed }
  }

  @Test func liveMatchGetsLongFreshnessTtlAndBoundedTransientRetriesRecover() async throws {
    let core = FakeCore(.paired)
    core.setFakeMatchedLanInstances([SyntheticVector1.instanceLower])
    let browserFactory = FakeBrowserFactory()
    // Attempt 1 times out; attempt 2 succeeds with 120 s DNS TTL.
    let resolver = FakeServiceResolver(
      .sequence([
        .failure(.timedOut),
        .success(
          BonjourResolutionOutput(tcpPort: 8443, txtRecords: [], addresses: ["192.168.10.55"], ttlSeconds: 120)),
      ]))
    let prefixes = FakeInterfacePrefixProvider([
      14: LanInterface(
        index: 14, name: "en0",
        onLinkPrefixes: [LanInterfacePrefix(address: "192.168.10.2", prefixLen: 24)])
    ])
    let coordinator = LanDiscoveryCoordinator(
      browserFactory: browserFactory,
      resolver: resolver,
      prefixProvider: prefixes,
      resolveRetryDelays: [.milliseconds(15), .milliseconds(25)],
      browserRetryDelays: [.milliseconds(15), .milliseconds(25)])
    coordinator.follow(core)
    defer { coordinator.stop() }

    core.cameToFront()
    _ = core.setLanDiscoveryStagedEnabled(true)
    try await until { browserFactory.startCount == 1 && coordinator.isBrowsing }
    let browser1 = try #require(browserFactory.latest)

    // Transient resolve timeout retries once and admits with the 35-minute live TTL (>= 2100 s) rather than 120 s!
    browser1.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower, serviceType: "_shaman._tcp", domain: "local.",
        interfaceIndex: 14, interfaceName: "en0"))
    try await until { core.recordedFakeLanResolutions().count == 1 }
    #expect(resolver.requests.withLock { $0.count } == 2)
    let recorded = try #require(core.recordedFakeLanResolutions().first)
    #expect(recorded.ttlSeconds == defaultLiveLanCandidateTtlSeconds)

    // Transient browser failure retries within the bounded budget and stops after exhausting it.
    browser1.emit(.failed)
    try await until { browserFactory.startCount == 2 && coordinator.isBrowsing }
    let browser2 = try #require(browserFactory.latest)
    browser2.emit(.failed)
    try await until { browserFactory.startCount == 3 && coordinator.isBrowsing }
    let browser3 = try #require(browserFactory.latest)
    browser3.emit(.failed)
    try await Task.sleep(for: .milliseconds(60))
    #expect(!coordinator.isBrowsing)
    #expect(browserFactory.startCount == 3, "transient browser retries are strictly bounded")
  }

  @Test func freshUnpairedPhoneNeverBrowsesAndServiceRemovedCancelsResolve() async throws {
    let fresh = FakeCore(.fresh)
    let freshFactory = FakeBrowserFactory()
    let freshCoordinator = LanDiscoveryCoordinator(
      browserFactory: freshFactory, resolver: FakeServiceResolver(), prefixProvider: FakeInterfacePrefixProvider([:]))
    freshCoordinator.follow(fresh)
    defer { freshCoordinator.stop() }

    fresh.cameToFront()
    _ = fresh.setLanDiscoveryStagedEnabled(true)
    try await Task.sleep(for: .milliseconds(30))
    #expect(!freshCoordinator.isBrowsing)
    #expect(freshFactory.startCount == 0)

    // Service removed cancels in-flight resolve and resolver policyDenied stops work.
    let core = FakeCore(.paired)
    core.setFakeMatchedLanInstances([SyntheticVector1.instanceLower])
    let browserFactory = FakeBrowserFactory()
    let resolver = FakeServiceResolver(.suspended)
    let prefixes = FakeInterfacePrefixProvider([
      14: LanInterface(
        index: 14, name: "en0",
        onLinkPrefixes: [LanInterfacePrefix(address: "192.168.10.2", prefixLen: 24)])
    ])
    let coordinator = LanDiscoveryCoordinator(
      browserFactory: browserFactory, resolver: resolver, prefixProvider: prefixes)
    coordinator.follow(core)
    defer { coordinator.stop() }

    core.cameToFront()
    _ = core.setLanDiscoveryStagedEnabled(true)
    try await until { browserFactory.startCount == 1 && coordinator.isBrowsing }
    let browser = try #require(browserFactory.latest)

    browser.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower, serviceType: "_shaman._tcp", domain: "local.",
        interfaceIndex: 14, interfaceName: "en0"))
    try await until { resolver.requests.withLock { $0.count } == 1 }
    browser.emit(.removed(instanceName: SyntheticVector1.instanceLower, interfaceIndex: 14))
    try await until {
      resolver.cancelledCount.load(ordering: .acquiring) == 1
        && core.recordedFakeLanRemovals().count == 1
    }

    resolver.setMode(.immediate(.failure(.policyDenied)))
    browser.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower, serviceType: "_shaman._tcp", domain: "local.",
        interfaceIndex: 14, interfaceName: "en0"))
    try await until {
      !coordinator.isBrowsing
        && browser.isCancelled
        && core.lanDiscoveryDirective().permission == .denied
    }
  }
}

// MARK: - End-to-End Real Rust LiveCore / UniFFI Integration Test

@Suite @MainActor struct LanDiscoveryLiveCoreBridgeTests {
  @Test func realRustLiveCoreMatchesSecretValidatesDualFamilyConfinementAndMalformedHints() async throws {
    let tempDir = FileManager.default.temporaryDirectory
      .appending(path: "shaman-lan-bridge-\(UUID().uuidString)", directoryHint: .isDirectory)
    try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
    defer { try? FileManager.default.removeItem(at: tempDir) }

    // Create a synthetic phone identity in the temp dir using the simulator enclave + memory store
    // (zero Keychain entitlement needed).
    let store = MemoryPhoneBlobStore()
    let enclave = ApplePhoneEnclaveBridge()
    let custody = PhoneIdentityCustody(
      directory: tempDir.path(percentEncoded: false), bridge: enclave, store: store)
    let loadedIdentity = try custody.loadOrCreate()

    // Seed one synthetic paired Remote and Vector 1 private discovery secret on disk.
    let remotesFile = tempDir.appending(path: "remotes.json")
    let remotesJson = """
      [
        {
          "name": "studio",
          "fingerprint": "\(SyntheticVector1.pinHex)",
          "ways": [
            { "direct": "192.168.10.20:7777" },
            { "relay": "https://relay.example.com" }
          ],
          "status": "available",
          "server_pin": "\(SyntheticVector1.pinHex)",
          "answered": []
        }
      ]
      """
    try Data(remotesJson.utf8).write(to: remotesFile)

    let secretsFile = tempDir.appending(path: "remote-discovery-secrets.json")
    let secretsJson = """
      {
        "version": 1,
        "local_identity_pin": "\(loadedIdentity.fingerprint())",
        "entries": [
          {
            "remote_name": "studio",
            "server_pin": "\(SyntheticVector1.pinHex)",
            "secret": "\(SyntheticVector1.secretBase64Url)"
          }
        ]
      }
      """
    try Data(secretsJson.utf8).write(to: secretsFile)

    // Open the REAL Rust ThinClient across UniFFI!
    let core = try LiveCore(
      directory: tempDir, enclave: enclave, store: store, legacyKeychainAccount: nil)

    // 1. Live Phase 1 launch has LAN discovery enabled by default (#1177);
    //    browsing starts in foreground with an eligible paired Remote and pauses in background.
    #expect(!core.lanDiscoveryDirective().shouldBrowse)
    core.cameToFront()
    #expect(core.lanDiscoveryDirective().shouldBrowse)
    core.leftFront()
    #expect(!core.lanDiscoveryDirective().shouldBrowse)
    core.cameToFront()
    #expect(core.lanDiscoveryDirective().shouldBrowse)

    // Dual-family resolver returning an off-link IPv4 alongside an on-link IPv6 (simulating DualFamilyAddressCollector).
    let browserFactory = FakeBrowserFactory()
    let resolver = FakeServiceResolver(
      .immediate(
        .success(
          BonjourResolutionOutput(
            tcpPort: 8443,
            txtRecords: [
              LanTxtEntry(key: "q", value: Data("not-a-port".utf8)),
              LanTxtEntry(key: "extra", value: Data("ignored".utf8)),
            ],
            addresses: ["10.99.0.1", "fd00:10::55", "169.254.1.2", "fe80::1"],
            ttlSeconds: 120))))
    let prefixes = FakeInterfacePrefixProvider([
      14: LanInterface(
        index: 14, name: "en0",
        onLinkPrefixes: [
          LanInterfacePrefix(address: "192.168.10.5", prefixLen: 24),
          LanInterfacePrefix(address: "fd00:10::5", prefixLen: 64),
        ])
    ])
    let coordinator = LanDiscoveryCoordinator(
      browserFactory: browserFactory, resolver: resolver, prefixProvider: prefixes)
    coordinator.follow(core)
    defer { coordinator.stop() }

    // 2. Single foreground NWBrowser starts automatically with serviceType `_shaman._tcp`.
    try await until { browserFactory.startCount == 1 && coordinator.isBrowsing }
    let browser = try #require(browserFactory.latest)
    #expect(browser.serviceType == "_shaman._tcp")
    let gen = browser.browseGeneration

    // 3. Unmatched / unpaired instance MUST NOT invoke DNSServiceResolve / DNSServiceGetAddrInfo!
    browser.emit(
      .added(
        instanceName: "aaaaaaaaaaaaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbbbbbbbbbbbb",
        serviceType: "_shaman._tcp",
        domain: "local.",
        interfaceIndex: 14,
        interfaceName: "en0"))
    try await Task.sleep(for: .milliseconds(40))
    #expect(resolver.requests.withLock { $0.isEmpty })

    // 4. Matched Vector 1 instance (UPPERCASE for case-insensitive DNS matching) resolves pinned to index 14!
    browser.emit(
      .added(
        instanceName: SyntheticVector1.instanceLower.uppercased(),
        serviceType: "_shaman._tcp",
        domain: "local.",
        interfaceIndex: 14,
        interfaceName: "en0"))
    try await until { resolver.requests.withLock { $0.count } == 1 }
    let req = try #require(resolver.requests.withLock { $0.first })
    #expect(req.interfaceIndex == 14)

    // 5. Direct UniFFI validation checks in Rust:
    //    - Route confinement: empty prefixes -> rejectedUncertainConfinement
    let noPrefixes = core.reportLanDiscoveryResolved(
      LanResolvedService(
        instanceName: SyntheticVector1.instanceLower,
        tcpPort: 8443,
        txtRecords: [],
        addresses: ["192.168.10.55"],
        interface: LanInterface(index: 14, name: "en0", onLinkPrefixes: []),
        ttlSeconds: 2100,
        browseGeneration: gen))
    #expect(noPrefixes.status == .rejectedUncertainConfinement)

    //    - Off-link + link-local only -> rejectedNoEligibleOnLinkAddresses
    let offLink = core.reportLanDiscoveryResolved(
      LanResolvedService(
        instanceName: SyntheticVector1.instanceLower,
        tcpPort: 8443,
        txtRecords: [],
        addresses: ["10.99.0.1", "169.254.1.2", "fe80::1"],
        interface: prefixes.interface(index: 14, name: "en0"),
        ttlSeconds: 2100,
        browseGeneration: gen))
    #expect(offLink.status == .rejectedNoEligibleOnLinkAddresses)
    #expect(offLink.skippedIneligibleOrOffLinkCount == 3)

    //    - Dual-family: off-link IPv4 + on-link IPv6 -> admits on-link IPv6 and skips off-link IPv4!
    let dualFamily = core.reportLanDiscoveryResolved(
      LanResolvedService(
        instanceName: SyntheticVector1.instanceLower,
        tcpPort: 8443,
        txtRecords: [LanTxtEntry(key: "q", value: Data("0".utf8))],
        addresses: ["10.99.0.1", "fd00:10::55"],
        interface: prefixes.interface(index: 14, name: "en0"),
        ttlSeconds: 2100,
        browseGeneration: gen))
    #expect(dualFamily.status == .admitted)
    #expect(dualFamily.admittedCount == 1)
    #expect(dualFamily.skippedIneligibleOrOffLinkCount == 1)

    //    - Zero port -> rejectedZeroPort
    let zeroPort = core.reportLanDiscoveryResolved(
      LanResolvedService(
        instanceName: SyntheticVector1.instanceLower,
        tcpPort: 0,
        txtRecords: [],
        addresses: ["192.168.10.55"],
        interface: prefixes.interface(index: 14, name: "en0"),
        ttlSeconds: 2100,
        browseGeneration: gen))
    #expect(zeroPort.status == .rejectedZeroPort)

    //    - Memory-only invariant: `remotes.json` on disk MUST NOT contain discovered IP `fd00:10::55`.
    let persistedRemotes = try String(contentsOf: remotesFile, encoding: .utf8)
    #expect(!persistedRemotes.contains("fd00:10::55"))

    // 6. Identical NetworkPathUpdate does NOT bump generation; changed VPN update DOES.
    let wifiPath = makePathUpdate(generation: 1)
    core.networkPathUpdated(wifiPath)
    let genAfterFirstPath = core.lanDiscoveryDirective().browseGeneration
    core.networkPathUpdated(wifiPath)
    #expect(core.lanDiscoveryDirective().browseGeneration == genAfterFirstPath)

    // 7. Stale generation after wake is rejected by Rust.
    let afterWake = core.noteSystemWake()
    #expect(afterWake.browseGeneration > genAfterFirstPath)
    let staleReport = core.reportLanDiscoveryResolved(
      LanResolvedService(
        instanceName: SyntheticVector1.instanceLower,
        tcpPort: 8443,
        txtRecords: [],
        addresses: ["192.168.10.55"],
        interface: prefixes.interface(index: 14, name: "en0"),
        ttlSeconds: 2100,
        browseGeneration: gen))
    #expect(staleReport.status == .rejectedStaleGeneration)

    // 8. Confirmed denial stops browsing and fences stale pre-denial directives.
    try await until { browserFactory.startCount == 2 && coordinator.isBrowsing }
    let browser2 = try #require(browserFactory.latest)
    let preDenial = core.lanDiscoveryDirective()
    browser2.emit(.policyDenied)
    try await until {
      !coordinator.isBrowsing && core.lanDiscoveryDirective().permission == .denied
    }
    coordinator.apply(preDenial)
    #expect(!coordinator.isBrowsing)
  }

  @Test @MainActor func passiveServersViewShowsDiscoveryRemedyPausedAccessAndCoalescedCheckConnectivity() async throws {
    let core = FakeCore(.limited)
    let window = core.window()
    let model = DeviceModel(core: window)
    let following = Task { await model.followServers() }
    defer { following.cancel() }

    try await until { model.servers != nil }
    let initial = try #require(model.servers)
    #expect(initial.discoveryStatus == "idle")
    #expect(initial.discoveryRemedy == nil)
    #expect(!initial.discoveryStatus.lowercased().contains("udp"))

    // Paused access surfaces its dedicated remedy separately from way status.
    let paused = try #require(initial.remotes.first { $0.name == "homelab" })
    #expect(paused.access == "Paused")
    #expect(paused.accessRemedy?.contains("paused") == true)

    // Denied local network permission surfaces Settings remedy passively without auto-probing.
    _ = core.reportLanDiscoveryPermission(.denied)
    try await until { model.servers?.discoveryRemedy != nil }
    let denied = try #require(model.servers)
    #expect(denied.discoveryStatus == "local network access denied")
    #expect(
      denied.discoveryRemedy
        == "Local network access is turned off. Allow local network access in Settings to find paired servers on this network."
    )
    #expect(core.connectivityCheckCount.load(ordering: .relaxed) == 0)

    // Explicit Check connectivity coalesces concurrent calls into a single check.
    let target = try #require(initial.remotes.first)
    async let first: () = model.checkConnectivity(target)
    async let second: () = model.checkConnectivity(target)
    _ = await (first, second)
    #expect(core.connectivityCheckCount.load(ordering: .relaxed) == 1)
  }
}

@MainActor
private final class NoopBackgroundTasks: BackgroundTasks {
  func begin(expired: @escaping @MainActor @Sendable () -> Void) -> UIBackgroundTaskIdentifier {
    .invalid
  }

  func end(_ task: UIBackgroundTaskIdentifier) {}
}
