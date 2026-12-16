import Foundation
import Network
import ShamanCore

/// Whether the phone has a network path and what interfaces/VPN state it carries, as `NWPathMonitor` says: the core
/// stops dialling without a path, checks every Remote on changes, and invalidates transient LAN discovery candidates
/// even when connectivity stays satisfied (such as VPN or Wi-Fi transitions).
enum NetworkPath {
  /// Typed path snapshots, now and again each time `NWPathMonitor` reports an update, until the stream ends.
  static func updates() -> AsyncStream<NetworkPathUpdate> {
    AsyncStream(bufferingPolicy: .bufferingNewest(8)) { continuation in
      let monitor = NWPathMonitor()
      monitor.pathUpdateHandler = { path in
        continuation.yield(snapshot(of: path))
      }
      continuation.onTermination = { _ in monitor.cancel() }
      monitor.start(queue: DispatchQueue(label: "com.jaketucker.shaman.network-path"))
    }
  }

  /// Extracts a deterministic typed snapshot from `path`.
  static func snapshot(of path: NWPath) -> NetworkPathUpdate {
    let interfaces = path.availableInterfaces
      .sorted { ($0.index, $0.name) < ($1.index, $1.name) }
    let interfaceEntries = interfaces.map { interface in
      "\(interface.name):\(interface.index):\(label(of: interface.type))"
    }
    let gatewayEntries = path.gateways.map { "\($0)" }.sorted()
    let signatureParts =
      interfaceEntries
      + (gatewayEntries.isEmpty ? [] : ["gw=\(gatewayEntries.joined(separator: "|"))"])
      + ["v4=\(path.supportsIPv4 ? 1 : 0)", "v6=\(path.supportsIPv6 ? 1 : 0)"]
    let hasVpn = interfaces.contains { interface in
      isVpnInterface(name: interface.name, type: interface.type)
    }
    return NetworkPathUpdate(
      hasPath: path.status == .satisfied,
      interfaceSignature: signatureParts.joined(separator: ","),
      hasVpn: hasVpn,
      isExpensive: path.isExpensive,
      isConstrained: path.isConstrained)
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
