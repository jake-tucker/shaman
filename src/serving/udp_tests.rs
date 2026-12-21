//! Focused regression tests for Phase 2 TCP-first + direct UDP listener
//! binding, `serving.udpPort`, covered interfaces, rebind, explicit external
//! ports, forwarding warnings, and the opt-in RC advertisement gate (Spec #1168,
//! ADR-0121, ADR-0124, #1189).

use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU16,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::future::BoxFuture;
use shaman_pairing::{
    DirectListenerOffer, DirectPorts, HostnameSpec, StagedDirectWay, StagedWay, parse_invite,
};
use shaman_protocol::{
    IssueInviteRequest, ListenerState, PeerCapability, PeerGrant, PostureCeiling, ServingSettings,
    ServingUdpPort,
};

use super::{
    DirectQuicListenerGuard, DirectQuicServerHook, ForwardingWarning, IdentityKey,
    InterfaceAddress, InterfaceScanner, OpenUdpListener, ServingConnectionCut, ServingController,
    ServingTransportSeam, UdpListenerState,
};

struct FixedScanner {
    interfaces: StdMutex<Vec<InterfaceAddress>>,
}

impl FixedScanner {
    fn with_ips(ips: &[&str]) -> Arc<Self> {
        let interfaces = ips
            .iter()
            .enumerate()
            .map(|(idx, raw)| InterfaceAddress {
                name: format!("eth{idx}"),
                ip: raw.parse().unwrap(),
                is_up: true,
                scope_id: Some((idx + 1) as u32),
            })
            .collect();
        Arc::new(Self {
            interfaces: StdMutex::new(interfaces),
        })
    }
}

impl InterfaceScanner for FixedScanner {
    fn scan(
        &self,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>
    {
        let out = self.interfaces.lock().unwrap().clone();
        Box::pin(async move { Ok(out) })
    }
}

struct RecordingQuicHook {
    attached_ports: StdMutex<Vec<u16>>,
    shutdowns: Arc<AtomicUsize>,
    cuts: StdMutex<Vec<ServingConnectionCut>>,
}

impl RecordingQuicHook {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            attached_ports: StdMutex::new(Vec::new()),
            shutdowns: Arc::new(AtomicUsize::new(0)),
            cuts: StdMutex::new(Vec::new()),
        })
    }
}

struct RecordingGuard {
    _socket: std::net::UdpSocket,
    shutdowns: Arc<AtomicUsize>,
}

impl DirectQuicListenerGuard for RecordingGuard {
    fn shutdown(self: Box<Self>) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            self.shutdowns.fetch_add(1, Ordering::AcqRel);
            drop(self._socket);
        })
    }
}

impl DirectQuicServerHook for RecordingQuicHook {
    fn attach_udp(
        &self,
        _seam: ServingTransportSeam,
        socket: std::net::UdpSocket,
        open: OpenUdpListener,
        listener_cut: ServingConnectionCut,
    ) -> BoxFuture<'static, std::result::Result<Box<dyn DirectQuicListenerGuard>, String>> {
        self.attached_ports
            .lock()
            .unwrap()
            .push(open.address.port());
        self.cuts.lock().unwrap().push(listener_cut);
        let shutdowns = Arc::clone(&self.shutdowns);
        Box::pin(async move {
            Ok(Box::new(RecordingGuard {
                _socket: socket,
                shutdowns,
            }) as Box<dyn DirectQuicListenerGuard>)
        })
    }
}

#[tokio::test]
async fn binds_tcp_first_then_udp_at_actual_port_and_falls_back_to_os_assigned_when_occupied() {
    let dir = tempfile::tempdir().unwrap();
    let serving = ServingController::for_tests(
        dir.path(),
        IdentityKey::new(dir.path()),
        "http://127.0.0.1:9",
    );

    // 1. Auto mode with port 0: binds TCP first, then binds UDP on the EXACT actual TCP port.
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            udp_port: ServingUdpPort::Auto,
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    let tcp_addr = serving.address().expect("TCP listener open");
    assert_ne!(tcp_addr.port(), 0);
    let udp_state = serving.udp_listener_state();
    let open_udp = udp_state.open().expect("UDP listener open alongside TCP");
    assert_eq!(open_udp.address.ip(), tcp_addr.ip());
    assert_eq!(
        open_udp.address.port(),
        tcp_addr.port(),
        "automatic mode tries UDP at the actual bound TCP port first"
    );
    assert!(!open_udp.explicit);
    assert!(!open_udp.os_assigned_fallback);
    assert!(serving.forwarding_warnings().is_empty());

    // 2. Occupy a specific port on UDP alone, then bind TCP to that port with Auto UDP:
    //    TCP binds on that exact port, and UDP falls back to a different OS-assigned port.
    let blocker = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let occupied_port = blocker.local_addr().unwrap().port();
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: occupied_port,
            udp_port: ServingUdpPort::Auto,
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    let tcp_addr2 = serving.address().expect("TCP listener bound");
    assert_eq!(tcp_addr2.port(), occupied_port);
    let open_udp2 = serving
        .udp_listener_state()
        .open()
        .expect("Auto mode falls back to OS-assigned UDP port when TCP port is busy on UDP");
    assert_ne!(open_udp2.address.port(), occupied_port);
    assert_ne!(open_udp2.address.port(), 0);
    assert!(!open_udp2.explicit);
    assert!(open_udp2.os_assigned_fallback);
    assert!(
        serving.forwarding_warnings().iter().any(|w| matches!(
            w,
            ForwardingWarning::UnfixedLocalUdpPort {
                os_assigned_fallback: true,
                ..
            }
        )),
        "OS-assigned UDP fallback should emit forwarding warning: {:?}",
        serving.forwarding_warnings()
    );
    drop(blocker);
    serving.shutdown().await;
}

#[tokio::test]
async fn explicit_serving_udp_port_failure_keeps_tcp_open_with_no_alternate_and_explains_failure() {
    let dir = tempfile::tempdir().unwrap();
    let scanner = FixedScanner::with_ips(&["198.51.100.10"]);
    let serving = ServingController::for_tests(
        dir.path(),
        IdentityKey::new(dir.path()),
        "http://127.0.0.1:9",
    )
    .with_direct_address_scanner(scanner)
    .with_direct_address_refresh_interval(Duration::from_secs(60));

    let blocker = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let blocked_port = NonZeroU16::new(blocker.local_addr().unwrap().port()).unwrap();

    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            udp_port: ServingUdpPort::Fixed(blocked_port),
            hostnames: vec!["dual.example:443 (udp 444)".into()],
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..ServingSettings::default()
        })
        .await
        .unwrap();

    // TCP stays open and working!
    let tcp_addr = serving
        .address()
        .expect("TCP must stay open when explicit serving.udpPort fails");
    assert!(matches!(
        *serving.listener().borrow(),
        ListenerState::Open { address } if address == tcp_addr
    ));

    // UDP is Failed with no alternate bound and a clear explanation.
    match serving.udp_listener_state() {
        UdpListenerState::Failed {
            requested_port,
            reason,
        } => {
            assert_eq!(requested_port, Some(blocked_port));
            assert!(
                reason.contains(&blocked_port.to_string()),
                "failure reason should name the requested port: {reason}"
            );
        }
        other => panic!("expected UdpListenerState::Failed, got {other:?}"),
    }
    assert!(serving.forwarding_warnings().iter().any(|w| matches!(
        w,
        ForwardingWarning::ExplicitUdpBindFailed { requested_port, .. } if *requested_port == blocked_port
    )));

    // Even when the opt-in RC advertisement toggle is ON, an unopened UDP port
    // is NEVER advertised!
    serving.set_advertise_direct_quic(true);
    assert!(serving.advertised_udp_listener().is_none());
    let mut request =
        IssueInviteRequest::offering(vec![shaman_protocol::Way::Direct(tcp_addr)]).granting(
            PeerGrant::new([PeerCapability::SessionsRead], PostureCeiling::Ask),
        );
    request.configured_hostnames = vec!["dual.example:443 (udp 444)".into()];
    request.manual_addresses = vec!["198.51.100.77:443 (udp 444)".into()];
    let issued = serving
        .issue_invite(request)
        .await
        .unwrap_or_else(|e| panic!("issue_invite failed: {}", e.message));
    let parsed = parse_invite(&issued.invite)
        .unwrap_or_else(|e| panic!("parse_invite failed: {}", e.message));
    assert!(
        parsed.staged_ways.iter().all(|w| !matches!(
            w,
            StagedWay::Direct(d) if d.ports().has_udp()
        )),
        "explicit UDP bind failure must advertise zero QUIC ports"
    );

    assert_eq!(
        serving.configured_hostnames.borrow()[0].to_string(),
        "dual.example:443 (udp 444)"
    );
    assert!(
        issued
            .direct
            .iter()
            .any(|d| d.to_string() == "dual.example:443")
    );
    assert!(
        issued
            .direct
            .iter()
            .any(|d| d.to_string() == "198.51.100.77:443")
    );
    // Release the occupied port and rebind UDP ONLY (TCP keeps the same port!).
    drop(blocker);
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: tcp_addr.port(),
            udp_port: ServingUdpPort::Auto,
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: tcp_addr.port(),
            udp_port: ServingUdpPort::Fixed(blocked_port),
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    assert_eq!(
        serving.address(),
        Some(tcp_addr),
        "UDP-only rebind keeps TCP listener uninterrupted"
    );
    let open = serving
        .udp_listener_state()
        .open()
        .expect("fixed serving.udpPort binds once port is free");
    assert_eq!(open.address.port(), blocked_port.get());
    assert!(open.explicit);
    serving.shutdown().await;
}

#[tokio::test]
async fn covered_interfaces_rebind_explicit_external_ports_and_rc_opt_in_gate() {
    let dir = tempfile::tempdir().unwrap();
    let scanner = FixedScanner::with_ips(&["198.51.100.10", "2001:db8::10"]);
    let serving = ServingController::for_tests(
        dir.path(),
        IdentityKey::new(dir.path()),
        "http://127.0.0.1:9",
    )
    .with_direct_address_scanner(scanner)
    .with_direct_address_refresh_interval(Duration::from_secs(60));
    let hook = RecordingQuicHook::new();
    serving.set_direct_quic_hook(Some(hook.clone()));

    // Bind IPv4 wildcard (0.0.0.0) so IPv4 is covered and IPv6 is NOT covered!
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            udp_port: ServingUdpPort::Auto,
            bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            hostnames: vec![
                "workstation.example".to_owned(),
                "edge.example:443".to_owned(),
            ],
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    let tcp_port = serving.address().unwrap().port();
    let udp_open = serving.udp_listener_state().open().unwrap();
    assert!(udp_open.covers_address(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10))));
    assert!(!udp_open.covers_address(IpAddr::V6("2001:db8::10".parse::<Ipv6Addr>().unwrap())));

    // Default (`advertise_direct_quic == true` in Phase 2, #1190): invites and
    // PairingUpdates emit actual available UDP ports for covered addresses and
    // listener-following names, and advertise `DirectH3`.
    assert!(serving.advertise_direct_quic());
    let peer_pin = shaman_pairing::IdentityMaterial::fresh().fingerprint();
    let expected_udp = NonZeroU16::new(udp_open.address.port()).unwrap();
    let issued_default = serving
        .issue_invite(
            IssueInviteRequest::offering(vec![shaman_protocol::Way::Direct(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)),
                tcp_port,
            ))])
            .granting(PeerGrant::new(
                [PeerCapability::SessionsRead],
                PostureCeiling::Ask,
            )),
        )
        .await
        .unwrap_or_else(|e| panic!("issue_invite failed: {}", e.message));
    let parsed_default = parse_invite(&issued_default.invite)
        .unwrap_or_else(|e| panic!("parse_invite failed: {}", e.message));
    assert!(parsed_default.staged_ways.iter().any(|w| matches!(
        w,
        StagedWay::Direct(d) if d.ports().udp == Some(expected_udp)
    )));
    serving
        .enroll(
            shaman_pairing::EnrollmentRequest {
                protocol_version: serving.protocol.version,
                phase: shaman_pairing::EnrollmentPhase::Commit,
                hostname: Some("peer-a".to_owned()),
                offer: None,
                network_sharing: None,
                network_sharing_seq: None,
                acked_serving_share: None,
                offer_network_read: None,
                offer_network_sharing: None,
                network_sharing_reviewed: false,
                retained_identity: false,
            },
            peer_pin,
            None,
            Some(parsed_default.token),
            false,
        )
        .unwrap_or_else(|e| panic!("enroll failed: {}", e.message));

    // When direct QUIC advertisement is explicitly disabled (TCP-only mode):
    // PairingUpdate and invites stay TCP-only and transport_support is empty!
    serving.set_advertise_direct_quic(false);
    let (update_tcp_only, _) = super::pairing_updates::build_pairing_update(&serving, peer_pin)
        .expect("enrolled peer gets update");
    assert!(update_tcp_only.transport_support.is_empty());
    match update_tcp_only.direct {
        DirectListenerOffer::Open {
            addresses,
            hostnames,
        } => {
            assert!(addresses.iter().all(|a| !a.ports.has_udp()));
            assert!(hostnames.iter().all(|h| !h.ports.has_udp()));
        }
        other => panic!("expected Open offer, got {other:?}"),
    }

    // Re-enable direct QUIC advertisement: dual-port emitted for covered
    // automatic IPs and listener-following names (including equal TCP == UDP!),
    // while explicit external TCP hostname stays TCP-only and emits a
    // forwarding warning!
    serving.set_advertise_direct_quic(true);
    let (update_rc, _) = super::pairing_updates::build_pairing_update(&serving, peer_pin).unwrap();
    assert!(
        update_rc
            .transport_support
            .contains(shaman_pairing::TransportFeature::DirectH3)
    );
    match update_rc.direct {
        DirectListenerOffer::Open {
            addresses,
            hostnames,
        } => {
            assert_eq!(addresses.len(), 1);
            assert_eq!(
                addresses[0].ports,
                DirectPorts {
                    tcp: NonZeroU16::new(tcp_port).unwrap(),
                    udp: Some(expected_udp),
                }
            );
            let bare = hostnames
                .iter()
                .find(|h| h.host.canonical_ascii() == "workstation.example")
                .expect("bare hostname follows listener");
            assert_eq!(bare.ports.tcp.get(), tcp_port);
            assert_eq!(bare.ports.udp, Some(expected_udp));

            let explicit_tcp = hostnames
                .iter()
                .find(|h| h.host.canonical_ascii() == "edge.example")
                .expect("explicit external TCP hostname preserved");
            assert_eq!(explicit_tcp.ports.tcp.get(), 443);
            assert_eq!(
                explicit_tcp.ports.udp, None,
                "explicit external TCP port must NEVER infer UDP forwarding"
            );
        }
        other => panic!("expected Open offer, got {other:?}"),
    }
    assert!(
        serving
            .forwarding_warnings()
            .iter()
            .any(|w| matches!(w, ForwardingWarning::ExternalTcpWithoutUdp { endpoint } if endpoint == "edge.example:443")),
        "explicit external TCP hostname should produce forwarding warning"
    );

    // Explicit dual-port hostname preserves its supplied external UDP port when local UDP is open.
    let explicit_dual = HostnameSpec::parse("dual.example:443")
        .unwrap()
        .with_explicit_udp(NonZeroU16::new(8443).unwrap())
        .unwrap();
    serving
        .set_staged_configured_hostnames(vec![
            HostnameSpec::parse("workstation.example").unwrap(),
            explicit_dual,
        ])
        .unwrap();
    let (update_dual, _) =
        super::pairing_updates::build_pairing_update(&serving, peer_pin).unwrap();
    match update_dual.direct {
        DirectListenerOffer::Open { hostnames, .. } => {
            let dual = hostnames
                .iter()
                .find(|h| h.host.canonical_ascii() == "dual.example")
                .unwrap();
            assert_eq!(dual.ports, DirectPorts::from_dual(443, 8443).unwrap());
        }
        other => panic!("expected Open offer, got {other:?}"),
    }

    // Rebind UDP to a new fixed port: old hook shuts down cleanly and its
    // listener_cut fires, bare hostname updates to new UDP port, explicit dual stays 443/8443!
    let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let new_fixed = NonZeroU16::new(probe.local_addr().unwrap().port()).unwrap();
    drop(probe);
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: tcp_port,
            udp_port: ServingUdpPort::Fixed(new_fixed),
            bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            hostnames: vec![
                "workstation.example".to_owned(),
                "edge.example:443".to_owned(),
            ],
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    assert_eq!(hook.shutdowns.load(Ordering::Acquire), 1);
    assert!(
        hook.cuts.lock().unwrap()[0].is_revoked(),
        "rebind must revoke prior direct UDP listener_cut immediately"
    );
    let (update_rebound, _) =
        super::pairing_updates::build_pairing_update(&serving, peer_pin).unwrap();
    match update_rebound.direct {
        DirectListenerOffer::Open {
            addresses,
            hostnames,
        } => {
            assert_eq!(addresses[0].ports.udp, Some(new_fixed));
            let bare = hostnames
                .iter()
                .find(|h| h.host.canonical_ascii() == "workstation.example")
                .unwrap();
            assert_eq!(bare.ports.udp, Some(new_fixed));
            let explicit_tcp = hostnames
                .iter()
                .find(|h| h.host.canonical_ascii() == "edge.example")
                .unwrap();
            assert_eq!(explicit_tcp.ports.tcp.get(), 443);
            assert_eq!(explicit_tcp.ports.udp, None);
        }
        other => panic!("expected Open offer, got {other:?}"),
    }

    // Turning listener OFF cuts direct UDP hook immediately.
    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: false,
            port: tcp_port,
            udp_port: ServingUdpPort::Fixed(new_fixed),
            bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    assert_eq!(serving.udp_listener_state(), UdpListenerState::Off);
    assert_eq!(hook.shutdowns.load(Ordering::Acquire), 2);
    assert!(hook.cuts.lock().unwrap()[1].is_revoked());
    serving.shutdown().await;
}

#[tokio::test]
async fn idle_tcp_acceptor_holds_zero_shared_admission_slots() {
    let dir = tempfile::tempdir().unwrap();
    let serving = ServingController::for_tests(
        dir.path(),
        IdentityKey::new(dir.path()),
        "http://127.0.0.1:9",
    );

    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            udp_port: ServingUdpPort::Auto,
            bind_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
            ..ServingSettings::default()
        })
        .await
        .unwrap();

    // Let the spawned PairingAcceptor task park inside `handshaken()` while idle.
    tokio::time::sleep(Duration::from_millis(20)).await;

    let admission = serving.handshake_admission.clone();
    let max_slots = admission.config().max_handshakes;
    assert_eq!(
        admission.available_slots(),
        max_slots,
        "idle TCP acceptor must hold zero shared admission slots"
    );

    // QUIC must be able to acquire ALL `max_slots` (all 64) simultaneously!
    let mut quic_slots = Vec::with_capacity(max_slots);
    for _ in 0..max_slots {
        let slot = admission
            .try_acquire_slot(shaman_pairing::pq::admission::ArrivalKind::Quic, None)
            .expect("all shared admission slots must be available to QUIC while TCP is idle");
        quic_slots.push(slot);
    }
    assert_eq!(admission.available_slots(), 0);
    drop(quic_slots);
    assert_eq!(admission.available_slots(), max_slots);
    serving.shutdown().await;
}

#[tokio::test]
async fn legacy_way_direct_invite_never_infers_local_udp_for_explicit_external_ips() {
    let dir = tempfile::tempdir().unwrap();
    let scanner = FixedScanner::with_ips(&["198.51.100.10"]);
    let serving = ServingController::for_tests(
        dir.path(),
        IdentityKey::new(dir.path()),
        "http://127.0.0.1:9",
    )
    .with_direct_address_scanner(scanner)
    .with_direct_address_refresh_interval(Duration::from_secs(60));

    serving
        .adopt(ServingSettings {
            enabled: true,
            listener: true,
            port: 0,
            udp_port: ServingUdpPort::Auto,
            bind_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            ..ServingSettings::default()
        })
        .await
        .unwrap();
    let tcp_port = serving.address().unwrap().port();
    let udp_port = serving.udp_listener_state().open().unwrap().address.port();

    // Opt-in RC dual-port advertisement ON with wildcard IPv4 UDP bound.
    serving.set_advertise_direct_quic(true);

    let auto_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 10)), tcp_port);
    let explicit_external_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 55)), 443);

    let issued = serving
        .issue_invite(
            IssueInviteRequest::offering(vec![
                shaman_protocol::Way::Direct(auto_addr),
                shaman_protocol::Way::Direct(explicit_external_addr),
            ])
            .granting(PeerGrant::new(
                [PeerCapability::SessionsRead],
                PostureCeiling::Ask,
            )),
        )
        .await
        .unwrap_or_else(|e| panic!("issue_invite failed: {}", e.message));

    let parsed = parse_invite(&issued.invite)
        .unwrap_or_else(|e| panic!("parse_invite failed: {}", e.message));
    let mut saw_auto = false;
    let mut saw_external = false;
    for way in &parsed.staged_ways {
        if let StagedWay::Direct(StagedDirectWay::Ip(ip)) = way {
            if ip.ip == auto_addr.ip() {
                saw_auto = true;
                assert_eq!(
                    ip.ports,
                    DirectPorts::from_dual(tcp_port, udp_port).unwrap(),
                    "observed automatic local IP must carry local UDP port"
                );
            } else if ip.ip == explicit_external_addr.ip() {
                saw_external = true;
                assert_eq!(
                    ip.ports,
                    DirectPorts::from_tcp(443).unwrap(),
                    "explicit external Way::Direct IP must NEVER infer local UDP port"
                );
            }
        }
    }
    assert!(saw_auto && saw_external);
    serving.shutdown().await;
}
