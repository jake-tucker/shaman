//! Shared direct-address normalization and eligibility rules (ADR-0119, #648).
//!
//! Re-exported from `shaman_protocol::direct_address` so one policy governs
//! Settings, CLI, TUI, Desktop, `shaman-pairing`, and `shaman-thin-client`.

pub use shaman_protocol::direct_address::{
    DirectAddressPolicy, DirectAddressRejection, MAX_DIRECT_ADDRESSES, is_local_network_direct_ip,
};

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

    use shaman_protocol::Way;

    use super::*;

    #[test]
    fn normalizes_mapped_ipv4_and_preserves_lan_vpn_ula_and_global_addresses() {
        let kept = [
            // Private LAN IPv4
            ("10.0.0.8:7777", "10.0.0.8:7777"),
            ("172.16.0.9:7777", "172.16.0.9:7777"),
            ("192.168.1.20:7777", "192.168.1.20:7777"),
            // VPN / Tailscale / CGNAT
            ("100.64.0.1:7777", "100.64.0.1:7777"),
            ("100.101.102.103:7777", "100.101.102.103:7777"),
            // Global IPv4
            ("198.51.100.4:7777", "198.51.100.4:7777"),
            ("203.0.113.10:8443", "203.0.113.10:8443"),
            // Mapped IPv4 normalized to IPv4
            ("[::ffff:192.168.1.20]:7777", "192.168.1.20:7777"),
            ("[::ffff:100.64.0.7]:7777", "100.64.0.7:7777"),
            ("[::ffff:203.0.113.10]:7777", "203.0.113.10:7777"),
            // IPv6 ULA & Tailscale IPv6
            ("[fc00::1]:7777", "[fc00::1]:7777"),
            (
                "[fd7a:115c:a1e0::1234:5678]:7777",
                "[fd7a:115c:a1e0::1234:5678]:7777",
            ),
            // Global IPv6
            ("[2001:db8::1]:7777", "[2001:db8::1]:7777"),
            ("[2606:4700::1]:8443", "[2606:4700::1]:8443"),
        ];

        for (input, expected) in kept {
            let addr: SocketAddr = input.parse().unwrap();
            let want: SocketAddr = expected.parse().unwrap();
            assert_eq!(
                DirectAddressPolicy::STANDARD.normalize_socket_addr(addr),
                Ok(want),
                "input {input} should normalize to {expected}"
            );
        }

        // Flowinfo on eligible IPv6 is stripped to 0.
        let with_flow = SocketAddr::V6(SocketAddrV6::new(
            "2001:db8::1".parse().unwrap(),
            7777,
            42,
            0,
        ));
        assert_eq!(
            DirectAddressPolicy::STANDARD.normalize_socket_addr(with_flow),
            Ok(SocketAddr::V6(SocketAddrV6::new(
                "2001:db8::1".parse().unwrap(),
                7777,
                0,
                0
            )))
        );
    }

    #[test]
    fn excludes_both_link_local_ranges_loopback_unspecified_multicast_broadcast_scopes_and_port_zero()
     {
        let rejected = [
            // IPv4 link-local 169.254.0.0/16
            ("169.254.0.0:7777", DirectAddressRejection::LinkLocal),
            ("169.254.1.2:7777", DirectAddressRejection::LinkLocal),
            ("169.254.255.255:7777", DirectAddressRejection::LinkLocal),
            (
                "[::ffff:169.254.1.2]:7777",
                DirectAddressRejection::LinkLocal,
            ),
            // IPv6 link-local fe80::/10
            ("[fe80::1]:7777", DirectAddressRejection::LinkLocal),
            ("[fe90::1234]:7777", DirectAddressRejection::LinkLocal),
            (
                "[febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff]:7777",
                DirectAddressRejection::LinkLocal,
            ),
            // Loopback
            ("127.0.0.1:7777", DirectAddressRejection::Loopback),
            ("127.255.255.254:7777", DirectAddressRejection::Loopback),
            ("[::1]:7777", DirectAddressRejection::Loopback),
            ("[::ffff:127.0.0.1]:7777", DirectAddressRejection::Loopback),
            // Unspecified
            ("0.0.0.0:7777", DirectAddressRejection::Unspecified),
            ("[::]:7777", DirectAddressRejection::Unspecified),
            ("[::ffff:0.0.0.0]:7777", DirectAddressRejection::Unspecified),
            // Multicast
            ("224.0.0.1:7777", DirectAddressRejection::Multicast),
            ("239.255.255.250:7777", DirectAddressRejection::Multicast),
            (
                "[::ffff:224.0.0.251]:7777",
                DirectAddressRejection::Multicast,
            ),
            ("[ff02::1]:7777", DirectAddressRejection::Multicast),
            ("[ff0e::1]:7777", DirectAddressRejection::Multicast),
            // Broadcast
            ("255.255.255.255:7777", DirectAddressRejection::Broadcast),
            (
                "[::ffff:255.255.255.255]:7777",
                DirectAddressRejection::Broadcast,
            ),
            // Zero port
            ("192.168.1.20:0", DirectAddressRejection::ZeroPort),
            ("[2001:db8::1]:0", DirectAddressRejection::ZeroPort),
        ];

        for (input, expected) in rejected {
            let addr: SocketAddr = input.parse().unwrap();
            assert_eq!(
                DirectAddressPolicy::STANDARD.normalize_socket_addr(addr),
                Err(expected),
                "input {input} must be rejected with {expected:?}"
            );
        }

        // Interface scopes on any IPv6 (link-local, global, ULA, or mapped IPv4) are rejected.
        for ip in [
            "fe80::1".parse::<Ipv6Addr>().unwrap(),
            "2001:db8::1".parse::<Ipv6Addr>().unwrap(),
            "fd7a::1".parse::<Ipv6Addr>().unwrap(),
            "::ffff:192.168.1.20".parse::<Ipv6Addr>().unwrap(),
            "::1".parse::<Ipv6Addr>().unwrap(),
        ] {
            let scoped = SocketAddr::V6(SocketAddrV6::new(ip, 7777, 0, 2));
            assert_eq!(
                DirectAddressPolicy::STANDARD.normalize_socket_addr(scoped),
                Err(DirectAddressRejection::InterfaceScope),
                "scoped {scoped} must be rejected"
            );
            assert_eq!(
                DirectAddressPolicy::ALLOWING_LOOPBACK.normalize_socket_addr(scoped),
                Err(DirectAddressRejection::InterfaceScope),
                "scoped {scoped} must stay rejected even with loopback allowed"
            );
        }
    }

    #[test]
    fn loopback_policy_only_relaxes_loopback_while_keeping_all_other_exclusions() {
        let policy = DirectAddressPolicy::ALLOWING_LOOPBACK;
        assert_eq!(
            policy.normalize_socket_addr("127.0.0.1:7777".parse().unwrap()),
            Ok(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7777)))
        );
        assert_eq!(
            policy.normalize_socket_addr("[::ffff:127.0.0.1]:7777".parse().unwrap()),
            Ok(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7777)))
        );
        assert_eq!(
            policy.normalize_socket_addr("[::1]:7777".parse().unwrap()),
            Ok(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::LOCALHOST,
                7777,
                0,
                0
            )))
        );
        assert_eq!(
            policy.normalize_socket_addr("169.254.1.2:7777".parse().unwrap()),
            Err(DirectAddressRejection::LinkLocal)
        );
        assert_eq!(
            policy.normalize_socket_addr("[fe80::1]:7777".parse().unwrap()),
            Err(DirectAddressRejection::LinkLocal)
        );
        assert_eq!(
            policy.normalize_socket_addr("0.0.0.0:7777".parse().unwrap()),
            Err(DirectAddressRejection::Unspecified)
        );
        assert_eq!(
            policy.normalize_socket_addr("224.0.0.1:7777".parse().unwrap()),
            Err(DirectAddressRejection::Multicast)
        );
        assert_eq!(
            policy.normalize_socket_addr("255.255.255.255:7777".parse().unwrap()),
            Err(DirectAddressRejection::Broadcast)
        );
    }

    #[test]
    fn sanitize_ways_skips_ineligible_direct_entries_normalizes_and_preserves_wsl_and_relays() {
        let ways = vec![
            Way::Direct(SocketAddr::V6(SocketAddrV6::new(
                "fe80::1".parse().unwrap(),
                7777,
                0,
                1,
            ))),
            Way::Direct("169.254.10.20:7777".parse().unwrap()),
            Way::Direct("127.0.0.1:7777".parse().unwrap()),
            Way::Direct("[::ffff:192.168.1.20]:7777".parse().unwrap()),
            Way::Direct("192.168.1.20:7777".parse().unwrap()),
            Way::Direct("255.255.255.255:7777".parse().unwrap()),
            Way::Wsl { port: 4096 },
            Way::Relay("http://127.0.0.1:8080".to_owned()),
            Way::Relay("https://relay.example.com".to_owned()),
            Way::Direct("[fd7a:115c::1]:7777".parse().unwrap()),
        ];

        assert_eq!(
            DirectAddressPolicy::STANDARD.sanitize_ways(&ways),
            vec![
                Way::Direct("192.168.1.20:7777".parse().unwrap()),
                Way::Wsl { port: 4096 },
                Way::Relay("http://127.0.0.1:8080".to_owned()),
                Way::Relay("https://relay.example.com".to_owned()),
                Way::Direct("[fd7a:115c::1]:7777".parse().unwrap()),
            ]
        );
    }

    #[test]
    fn local_network_classification_excludes_link_local_and_normalizes_mapped_ipv4() {
        assert!(is_local_network_direct_ip("192.168.1.20".parse().unwrap()));
        assert!(is_local_network_direct_ip("10.0.0.4".parse().unwrap()));
        assert!(is_local_network_direct_ip("172.16.0.9".parse().unwrap()));
        assert!(is_local_network_direct_ip(
            "::ffff:192.168.1.20".parse().unwrap()
        ));
        assert!(is_local_network_direct_ip("fd7a:115c::1".parse().unwrap()));
        assert!(!is_local_network_direct_ip("fe80::1".parse().unwrap()));
        assert!(!is_local_network_direct_ip("169.254.3.1".parse().unwrap()));
        assert!(!is_local_network_direct_ip("100.64.0.7".parse().unwrap()));
        assert!(!is_local_network_direct_ip("127.0.0.1".parse().unwrap()));
        assert!(!is_local_network_direct_ip("203.0.113.9".parse().unwrap()));
    }

    #[test]
    fn listener_state_reachable_by_others_matches_standard_direct_policy() {
        use shaman_protocol::ListenerState;

        for (addr, expected) in [
            // Wildcard binds can reach others via up host interfaces.
            ("0.0.0.0:7777", true),
            ("[::]:7777", true),
            ("[::ffff:0.0.0.0]:7777", true),
            // Eligible specific binds.
            ("192.168.1.20:7777", true),
            ("100.64.0.7:7777", true),
            ("[::ffff:192.168.1.20]:7777", true),
            ("[fd7a:115c::1]:7777", true),
            ("[2001:db8::1]:7777", true),
            // Ineligible specific binds.
            ("127.0.0.1:7777", false),
            ("[::1]:7777", false),
            ("[::ffff:127.0.0.1]:7777", false),
            ("169.254.1.2:7777", false),
            ("[::ffff:169.254.1.2]:7777", false),
            ("[fe80::1]:7777", false),
            ("224.0.0.1:7777", false),
            ("[ff02::1]:7777", false),
            ("255.255.255.255:7777", false),
        ] {
            let address: SocketAddr = addr.parse().unwrap();
            assert_eq!(
                ListenerState::Open { address }.reachable_by_others(),
                expected,
                "{addr}"
            );
            if !address.ip().to_canonical().is_unspecified() {
                assert_eq!(
                    DirectAddressPolicy::STANDARD.is_eligible_socket_addr(address),
                    expected,
                    "{addr} agrees with standard policy"
                );
            }
        }
        let scoped = SocketAddr::V6(SocketAddrV6::new(
            "2001:db8::1".parse().unwrap(),
            7777,
            0,
            2,
        ));
        assert!(!ListenerState::Open { address: scoped }.reachable_by_others());
    }
}
