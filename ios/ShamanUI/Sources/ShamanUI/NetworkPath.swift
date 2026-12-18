import Foundation
import Network
import ShamanCore
import Synchronization

/// Whether the phone has a network path and what typed interfaces, gateways, address families, VPN, expense,
/// constraints, and policy-failure state it carries, as `NWPathMonitor` says: the core stops dialling without a path,
/// validates and prepares alternatives on route/VPN/family changes even while satisfied, suppresses speculation in Low
/// Data Mode, and fences stale updates by monotonic generation.
enum NetworkPath {
  /// Typed path snapshots with strictly increasing `generation`, now and again each time `NWPathMonitor` reports an
  /// update, until the stream ends.
  static func updates() -> AsyncStream<NetworkPathUpdate> {
    AsyncStream(bufferingPolicy: .bufferingNewest(8)) { continuation in
      let monitor = NWPathMonitor()
      let nextGeneration = Atomic<UInt64>(1)
      monitor.pathUpdateHandler = { path in
        let generation = nextGeneration.wrappingAdd(1, ordering: .acquiringAndReleasing).oldValue
        continuation.yield(snapshot(of: path, generation: generation))
      }
      continuation.onTermination = { _ in monitor.cancel() }
      monitor.start(queue: DispatchQueue(label: "com.jaketucker.shaman.network-path"))
    }
  }

  /// Extracts a deterministic typed snapshot from `path`, stamped with `generation`.
  static func snapshot(of path: NWPath, generation: UInt64 = 0) -> NetworkPathUpdate {
    let sortedInterfaces = path.availableInterfaces
      .sorted { ($0.index, $0.name) < ($1.index, $1.name) }
    let typedInterfaces = sortedInterfaces.map { interface in
      NetworkInterface(
        index: UInt32(max(0, interface.index)),
        name: interface.name,
        kind: interfaceKind(of: interface.type),
        isVpn: isVpnInterface(name: interface.name, type: interface.type))
    }
    let interfaceEntries = sortedInterfaces.map { interface in
      "\(interface.name):\(interface.index):\(label(of: interface.type))"
    }
    let gatewayEntries = path.gateways.map { "\($0)" }.sorted()
    let signatureParts =
      interfaceEntries
      + (gatewayEntries.isEmpty ? [] : ["gw=\(gatewayEntries.joined(separator: "|"))"])
      + ["v4=\(path.supportsIPv4 ? 1 : 0)", "v6=\(path.supportsIPv6 ? 1 : 0)"]
    let hasVpn = typedInterfaces.contains { $0.isVpn }
    let hasPath = path.status == .satisfied
    return NetworkPathUpdate(
      generation: generation,
      hasPath: hasPath,
      interfaceSignature: signatureParts.joined(separator: ","),
      interfaces: typedInterfaces,
      gateways: gatewayEntries,
      supportsIpv4: path.supportsIPv4,
      supportsIpv6: path.supportsIPv6,
      hasVpn: hasVpn,
      isExpensive: path.isExpensive,
      isConstrained: path.isConstrained,
      unsatisfiedReason: hasPath ? .none : unsatisfiedReason(of: path.unsatisfiedReason))
  }

  static func isVpnInterface(name: String, type: NWInterface.InterfaceType) -> Bool {
    if type == .other {
      return true
    }
    let lower = name.lowercased()
    return lower.hasPrefix("utun")
      || lower.hasPrefix("ipsec")
      || lower.hasPrefix("ppp")
      || lower.hasPrefix("tun")
      || lower.hasPrefix("tap")
      || lower.hasPrefix("wg")
  }

  static func interfaceKind(of type: NWInterface.InterfaceType) -> NetworkInterfaceKind {
    switch type {
    case .wifi: .wifi
    case .cellular: .cellular
    case .wiredEthernet: .ethernet
    case .loopback: .loopback
    case .other: .other
    @unknown default: .unknown
    }
  }

  static func unsatisfiedReason(of reason: NWPath.UnsatisfiedReason) -> NetworkUnsatisfiedReason {
    switch reason {
    case .notAvailable: .notAvailable
    case .cellularDenied: .cellularDenied
    case .wifiDenied: .wifiDenied
    case .localNetworkDenied: .localNetworkDenied
    case .vpnInactive: .vpnInactive
    @unknown default: .other
    }
  }

  private static func label(of type: NWInterface.InterfaceType) -> String {
    switch type {
    case .wifi: "wifi"
    case .cellular: "cellular"
    case .wiredEthernet: "ethernet"
    case .loopback: "loopback"
    case .other: "other"
    @unknown default: "unknown"
    }
  }
}
