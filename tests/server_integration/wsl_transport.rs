//! Cross-platform integration tests for `Way::Wsl`, host-only WSL serving,
//! Invite inclusion rules, `Offer to pair back`, and Windows `VmId` listener
//! re-bind using an injected virtual `(vm_id, port)` [`WslTransport`].

use std::sync::Arc;

use shaman::{
    managed_client::{ManagedClient, ManagedClientConfig},
    protocol::{
        AnswerOfferRequest, InviteOfferAnswer, InviteRelays, OfferInviteRequest,
        RedeemInviteRequest, RemoteStatus, SettingMutation, Way, WayLeftOut,
    },
    server::{
        RunningServer, ServerConfig, ServerTimings, WINDOWS_HOST_PORT_END, WINDOWS_HOST_PORT_START,
        WSL_DISTRO_PORT_END, WSL_DISTRO_PORT_START, WslPortScope,
    },
};
use shaman_pairing::{UnsupportedWslTransport, VmId, WslTransport, wsl::testing::VirtualWslBus};
use tokio::time::{Duration, Instant};
use uuid::Uuid;

use super::{receive_initial_state, server};

fn fast_wsl_timings(transport: Arc<dyn WslTransport>, offer_loopback: bool) -> ServerTimings {
    ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        serving_handshake_timeout: Duration::from_secs(5),
        pair_back_invite_ttl: Duration::from_secs(5),
        pair_back_retry_interval: Duration::from_millis(25),
        pair_back_offers_loopback: offer_loopback,
        ..ServerTimings::default()
    }
    .with_wsl_transport(transport)
}

async fn spawn_server(
    channel: &str,
    transport: Arc<dyn WslTransport>,
    offer_loopback: bool,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    tempfile::TempDir,
    std::path::PathBuf,
    RunningServer,
    ManagedClient,
) {
    let state_dir = tempfile::tempdir().expect("create state dir");
    let data_dir = tempfile::tempdir().expect("create data dir");
    let config_dir = tempfile::tempdir().expect("create config dir");
    let config = ServerConfig::new(state_dir.path(), channel)
        .expect("configure Server")
        .with_data_dir(data_dir.path())
        .with_config_dir(config_dir.path());
    let channel_data_dir = config.data_dir().to_path_buf();
    let running = server::spawn_with_timings(config, fast_wsl_timings(transport, offer_loopback))
        .await
        .expect("spawn Server");
    let mut client = ManagedClient::connect(
        ManagedClientConfig::new(state_dir.path(), channel).expect("configure Client"),
    )
    .await
    .expect("attach Client");
    receive_initial_state(&mut client).await;
    (
        state_dir,
        data_dir,
        config_dir,
        channel_data_dir,
        running,
        client,
    )
}

async fn wait_for_remote(client: &ManagedClient, name: &str) -> shaman::protocol::Remote {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(remote) = client
            .list_remotes()
            .await
            .expect("list remotes")
            .into_iter()
            .find(|remote| remote.name == name)
        {
            return remote;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Remote `{name}` to appear"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Two real Shaman Servers complete host-only WSL serving (zero TCP/LAN
/// exposure), Invite issuance & redemption over `Way::Wsl`, pinned-key mutual
/// TLS 1.3 + HTTP/2, `Offer to pair back` in the reverse direction, Windows
/// `VmId` rotation listener re-bind, and `serving.enabled` governance.
#[tokio::test]
async fn two_real_servers_pair_pair_back_and_rebind_vm_id_over_way_wsl() {
    let vm1 = VmId(Uuid::new_v4());
    let vm2 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);

    let (_win_state, _win_data_root, _win_cfg, win_data, win_server, win_client) =
        spawn_server("wsl-win-test", bus.windows_transport(), false).await;
    let (_wsl_state, _wsl_data_root, _wsl_cfg, wsl_data, wsl_server, wsl_client) =
        spawn_server("wsl-distro-test", bus.wsl_transport(), false).await;

    // 1. Configure WSL2 distro Server for host-only WSL serving:
    //    `serving.listener = false` (zero TCP/LAN exposure), `serving.enabled = true`.
    wsl_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .expect("disable TCP listener inside WSL2");
    wsl_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable Serving inside WSL2");
    let wsl_port = wsl_server
        .enable_wsl_serving(WslPortScope::WslDistro {
            distro: "Ubuntu-24.04",
            channel: "release",
        })
        .await
        .expect("enable WSL serving on WSL2 Server");
    assert!(
        (WSL_DISTRO_PORT_START..=WSL_DISTRO_PORT_END).contains(&wsl_port),
        "WSL2 vsock port {wsl_port:#x} must be in 0x5348_0000..=0x5348_FFFF"
    );
    assert_eq!(
        wsl_server.serving_address(),
        None,
        "host-only WSL serving opens zero TCP/LAN listeners"
    );
    assert_eq!(wsl_server.wsl_way(), Some(Way::Wsl { port: wsl_port }));
    assert!(
        wsl_data.join("wsl-serving.json").exists(),
        "WSL serving state persists in channel-local data_dir"
    );

    // 2. When WSL serving is the ONLY enabled way, a default offer_invite
    //    automatically includes `Way::Wsl { port }`.
    let wsl_invite = match wsl_client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .expect("offer WSL-only Invite")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected Issued WSL-only Invite, got {other:?}"),
    };
    assert_eq!(wsl_invite.ways, vec![Way::Wsl { port: wsl_port }]);

    // 3. Configure Windows Server for host-only WSL serving (`serving.listener = false`)
    //    so it can offer to pair back over `Way::Wsl` with zero LAN exposure.
    win_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .expect("keep Windows TCP listener off");
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable Serving on Windows");
    let win_port = win_server
        .enable_wsl_serving(WslPortScope::WindowsHost { channel: "release" })
        .await
        .expect("enable WSL serving on Windows Server");
    assert!(
        (WINDOWS_HOST_PORT_START..=WINDOWS_HOST_PORT_END).contains(&win_port),
        "Windows vsock port {win_port:#x} must be in 0x5349_0000..=0x5349_FFFF"
    );
    assert_eq!(win_server.serving_address(), None);
    assert_eq!(win_server.wsl_way(), Some(Way::Wsl { port: win_port }));
    assert!(win_data.join("wsl-serving.json").exists());

    // 4. Windows previews and redeems WSL2's Invite over `Way::Wsl` with `pair_back: true`.
    let preview = win_client
        .preview_invite(wsl_invite.invite.clone())
        .await
        .expect("preview WSL Invite");
    assert_eq!(preview.ways, vec![Way::Wsl { port: wsl_port }]);

    let ubuntu_remote = win_client
        .redeem_invite(RedeemInviteRequest {
            invite: wsl_invite.invite,
            name: Some("ubuntu".to_owned()),
            ways: Vec::new(),
            pair_back: true,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("redeem WSL Invite over AF_HYPERV <-> AF_VSOCK mutual TLS 1.3");
    assert_eq!(ubuntu_remote.name, "ubuntu");
    assert_eq!(ubuntu_remote.ways, vec![Way::Wsl { port: wsl_port }]);

    let health = win_client
        .probe_remote("ubuntu")
        .await
        .expect("probe WSL2 Remote");
    assert_eq!(health.status, RemoteStatus::Available);

    // 5. WSL2 accepts Windows's pair-back offer; Windows issues a bound Invite
    //    carrying `Way::Wsl { port: win_port }`, and WSL2 redeems it back.
    let offers = wsl_client
        .list_offers()
        .await
        .expect("list pair-back offers on WSL2");
    assert_eq!(offers.held.len(), 1);
    let offer_id = offers.held[0].id;
    wsl_client
        .answer_offer(
            offer_id,
            AnswerOfferRequest::Accept {
                name: "windows".to_owned(),
                network_sharing: None,
            },
        )
        .await
        .expect("accept Windows pair-back offer");
    // Connect from Windows so it hears the acceptance on OFFERED_RELAYS_PATH and meets the offer.
    win_client
        .probe_remote("ubuntu")
        .await
        .expect("probe ubuntu to trigger pair-back settlement");

    let windows_remote = wait_for_remote(&wsl_client, "windows").await;
    assert_eq!(windows_remote.ways, vec![Way::Wsl { port: win_port }]);
    let reverse_health = wsl_client
        .probe_remote("windows")
        .await
        .expect("probe Windows Remote from WSL2");
    assert_eq!(reverse_health.status, RemoteStatus::Available);

    // 6. Simulate WSL2 VM restart rotating `VmId` (`vm1 -> vm2`):
    //    Old Windows AF_HYPERV listener bound to `vm1` is unreachable until
    //    Windows re-binds to `vm2`, keeping the same stable `win_port`.
    bus.rotate_vm_id(Some(vm2));
    // Re-start a fresh WSL2 listener isn't needed to test WSL2 -> Windows,
    // which dials the Windows host listener on `(vm2, win_port)`.
    let after_rotation = wsl_client
        .probe_remote("windows")
        .await
        .expect("probe Windows before re-bind");
    assert_eq!(
        after_rotation.status,
        RemoteStatus::Unavailable,
        "stale vm1 AF_HYPERV listener must be unreachable after VmId rotation"
    );

    win_server
        .rebind_wsl_vm_id(Some(vm2))
        .await
        .expect("re-bind Windows AF_HYPERV listener to vm2");
    assert_eq!(
        win_server.wsl_way(),
        Some(Way::Wsl { port: win_port }),
        "re-binding to new VmId preserves the persisted vsock port"
    );
    let after_rebind = wsl_client
        .probe_remote("windows")
        .await
        .expect("probe Windows after VmId re-bind");
    assert_eq!(
        after_rebind.status,
        RemoteStatus::Available,
        "WSL2 reaches Windows again immediately after AF_HYPERV VmId re-bind"
    );

    // 7. Turning `serving.enabled` off stops the WSL listener; turning it back
    //    on restores it on the persisted port while keeping `serving.listener = false`.
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(false) })
        .await
        .expect("turn Serving off on Windows");
    assert_eq!(win_server.wsl_way(), None);
    let while_off = wsl_client
        .probe_remote("windows")
        .await
        .expect("probe Windows while Serving is off");
    assert_eq!(while_off.status, RemoteStatus::Unavailable);

    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("turn Serving back on");
    assert_eq!(win_server.serving_address(), None);
    assert_eq!(win_server.wsl_way(), Some(Way::Wsl { port: win_port }));
    let back_on = wsl_client
        .probe_remote("windows")
        .await
        .expect("probe Windows once Serving is back on");
    assert_eq!(back_on.status, RemoteStatus::Available);

    win_server.shutdown().await.expect("stop Windows Server");
    wsl_server.shutdown().await.expect("stop WSL2 Server");
}

/// Invite inclusion rules when LAN and WSL serving are BOTH enabled:
/// - Default `offer_invite` omits `Way::Wsl` so external Invites stay clean.
/// - `offer_invite` with `wsl: Some(true)` (`--wsl`) includes `Way::Wsl`.
/// - `prepare_serving` exposes `wsl_way` for `/serve` opt-in toggling.
/// - `Offer to pair back` excludes `Way::Wsl` for non-WSL Peers and includes
///   `Way::Wsl` automatically for WSL Peers (identified via `Way::Wsl` or
///   `ArrivedFrom::Wsl`).
#[tokio::test]
async fn invite_inclusion_rules_distinguish_wsl_flag_opt_in_and_pair_back_peers() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);

    // Windows Server with BOTH LAN (loopback for tests) AND WSL serving enabled.
    let (_win_state, _win_data_root, _win_cfg, _win_data, win_server, win_client) =
        spawn_server("wsl-rules-win", bus.windows_transport(), true).await;
    win_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .expect("bind loopback for test LAN");
    win_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .expect("use ephemeral TCP port");
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .expect("enable Serving on Windows");
    let win_tcp = win_server
        .serving_address()
        .expect("Windows LAN listener is open");
    let win_wsl_port = win_server
        .enable_wsl_serving(WslPortScope::WindowsHost { channel: "release" })
        .await
        .expect("enable WSL serving alongside LAN");

    // 1. Default `offer_invite` (`wsl: None`) leaves `Way::Wsl` out when LAN is enabled.
    let default_invite = match win_client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .expect("offer default Invite")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected Issued default Invite, got {other:?}"),
    };
    assert!(default_invite.ways.contains(&Way::Direct(win_tcp)));
    assert!(
        !default_invite
            .ways
            .iter()
            .any(|way| matches!(way, Way::Wsl { .. })),
        "Way::Wsl must be opt-in when LAN is also enabled"
    );

    // 2. Explicit `--wsl` (`wsl: Some(true)`) includes `Way::Wsl` alongside LAN,
    //    and `--wsl --no-addresses --no-relays` offers `Way::Wsl` alone.
    let with_wsl = match win_client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .expect("offer Invite with --wsl")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected Issued --wsl Invite, got {other:?}"),
    };
    assert!(with_wsl.ways.contains(&Way::Direct(win_tcp)));
    assert!(with_wsl.ways.contains(&Way::Wsl { port: win_wsl_port }));

    let wsl_only_invite = match win_client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .expect("offer WSL-only Invite via --wsl")
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected Issued WSL-only Invite, got {other:?}"),
    };
    assert_eq!(wsl_only_invite.ways, vec![Way::Wsl { port: win_wsl_port }]);

    // 3. `/serve` preparation reports both LAN addresses and `wsl_way` for opt-in toggle.
    let prep = win_client
        .prepare_serving()
        .await
        .expect("prepare Serving for /serve");
    assert!(prep.addresses.contains(&Way::Direct(win_tcp)));
    assert_eq!(prep.wsl_way, Some(Way::Wsl { port: win_wsl_port }));

    // 4. `Offer to pair back` toward a NON-WSL Peer omits `Way::Wsl` when LAN is enabled.
    let (_lan_state, _lan_data_root, _lan_cfg, _lan_data, lan_server, lan_client) =
        spawn_server("wsl-rules-lan", Arc::new(UnsupportedWslTransport), true).await;
    lan_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .unwrap();
    lan_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    lan_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();
    let lan_invite = match lan_client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .unwrap()
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected LAN Invite, got {other:?}"),
    };
    win_client
        .redeem_invite(RedeemInviteRequest {
            invite: lan_invite.invite,
            name: Some("mac-peer".to_owned()),
            ways: Vec::new(),
            pair_back: true,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("Windows pairs with non-WSL Peer offering pair-back");
    let lan_offers = lan_client.list_offers().await.unwrap();
    assert_eq!(lan_offers.held.len(), 1);
    lan_client
        .answer_offer(
            lan_offers.held[0].id,
            AnswerOfferRequest::Accept {
                name: "win-lan".to_owned(),
                network_sharing: None,
            },
        )
        .await
        .unwrap();
    win_client.probe_remote("mac-peer").await.unwrap();
    let win_on_lan = wait_for_remote(&lan_client, "win-lan").await;
    assert_eq!(
        win_on_lan.ways,
        vec![Way::Direct(win_tcp)],
        "pair-back to a non-WSL Peer must not leak Way::Wsl when LAN is enabled"
    );

    // 5. `Offer to pair back` toward a WSL Peer (identified via `Way::Wsl`)
    //    automatically includes `Way::Wsl` EVEN WHEN LAN is also enabled!
    let (_wsl_state, _wsl_data_root, _wsl_cfg, _wsl_data, wsl_server, wsl_client) =
        spawn_server("wsl-rules-distro", bus.wsl_transport(), false).await;
    wsl_client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .unwrap();
    wsl_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();
    let wsl_port = wsl_server
        .enable_wsl_serving(WslPortScope::WslDistro {
            distro: "Debian",
            channel: "release",
        })
        .await
        .unwrap();
    let wsl_invite = match wsl_client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .unwrap()
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected WSL Invite, got {other:?}"),
    };
    assert_eq!(wsl_invite.ways, vec![Way::Wsl { port: wsl_port }]);

    win_client
        .redeem_invite(RedeemInviteRequest {
            invite: wsl_invite.invite,
            name: Some("debian".to_owned()),
            ways: Vec::new(),
            pair_back: true,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .expect("Windows pairs with WSL Peer offering pair-back");
    let wsl_offers = wsl_client.list_offers().await.unwrap();
    assert_eq!(wsl_offers.held.len(), 1);
    wsl_client
        .answer_offer(
            wsl_offers.held[0].id,
            AnswerOfferRequest::Accept {
                name: "windows".to_owned(),
                network_sharing: None,
            },
        )
        .await
        .unwrap();
    win_client.probe_remote("debian").await.unwrap();
    let win_on_wsl = wait_for_remote(&wsl_client, "windows").await;
    assert!(
        win_on_wsl.ways.contains(&Way::Wsl { port: win_wsl_port }),
        "pair-back to a WSL Peer must automatically include Way::Wsl alongside LAN: {:?}",
        win_on_wsl.ways
    );

    win_server.shutdown().await.unwrap();
    lan_server.shutdown().await.unwrap();
    wsl_server.shutdown().await.unwrap();
}

/// Even when a Peer's Invite only carries `Way::Direct`, if that Peer has
/// connected to this Server over `ArrivedFrom::Wsl`, `Offer to pair back`
/// still identifies it as a WSL Peer and includes `Way::Wsl`.
#[tokio::test]
async fn pair_back_identifies_wsl_peer_via_arrived_from_wsl() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);

    let (_win_state, _win_data_root, _win_cfg, _win_data, win_server, win_client) =
        spawn_server("wsl-arrived-win", bus.windows_transport(), true).await;
    win_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .unwrap();
    win_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    win_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();
    let win_wsl_port = win_server
        .enable_wsl_serving(WslPortScope::WindowsHost { channel: "release" })
        .await
        .unwrap();

    let (_wsl_state, _wsl_data_root, _wsl_cfg, _wsl_data, wsl_server, wsl_client) =
        spawn_server("wsl-arrived-distro", bus.wsl_transport(), true).await;
    wsl_client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .unwrap();
    wsl_client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    wsl_client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();

    // Step 1: WSL connects to Windows over `Way::Wsl` (`ArrivedFrom::Wsl`) and then removes it
    // (withdrawing its Peer record so a fresh pair-back offer is allowed).
    let win_wsl_invite = match win_client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .unwrap()
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected WSL-only Invite, got {other:?}"),
    };
    wsl_client
        .redeem_invite(RedeemInviteRequest {
            invite: win_wsl_invite.invite,
            name: Some("windows-temp".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .unwrap();
    wsl_client.remove_remote("windows-temp").await.unwrap();

    // Step 2: WSL issues a `Way::Direct`-only Invite (no `Way::Wsl` in the Invite).
    let wsl_direct_invite = match wsl_client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap()
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected Direct-only Invite, got {other:?}"),
    };
    assert!(
        !wsl_direct_invite
            .ways
            .iter()
            .any(|way| matches!(way, Way::Wsl { .. }))
    );

    // Step 3: Windows redeems that Direct-only Invite with `pair_back: true`.
    // Because WSL previously arrived via `ArrivedFrom::Wsl`, Windows still
    // includes `Way::Wsl` in its bound pair-back Invite!
    win_client
        .redeem_invite(RedeemInviteRequest {
            invite: wsl_direct_invite.invite,
            name: Some("ubuntu-direct".to_owned()),
            ways: Vec::new(),
            pair_back: true,
            network_sharing: None,
            network_sharing_reviewed: false,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        })
        .await
        .unwrap();
    let offers = wsl_client.list_offers().await.unwrap();
    assert_eq!(offers.held.len(), 1);
    wsl_client
        .answer_offer(
            offers.held[0].id,
            AnswerOfferRequest::Accept {
                name: "windows-back".to_owned(),
                network_sharing: None,
            },
        )
        .await
        .unwrap();
    win_client.probe_remote("ubuntu-direct").await.unwrap();
    let windows_back = wait_for_remote(&wsl_client, "windows-back").await;
    assert!(
        windows_back.ways.contains(&Way::Wsl { port: win_wsl_port }),
        "Peer recognized via ArrivedFrom::Wsl must receive Way::Wsl on pair-back: {:?}",
        windows_back.ways
    );

    win_server.shutdown().await.unwrap();
    wsl_server.shutdown().await.unwrap();
}

/// Regression test for #1035: when LAN or Relay serving is enabled alongside
/// WSL serving, `offer_invite` with `wsl: None` must NOT silently auto-include
/// `Way::Wsl` just because the requested non-WSL ways came back empty (e.g.
/// `--no-addresses`, loopback-only LAN bind, or `--no-relays`).
#[tokio::test]
async fn offer_invite_does_not_auto_include_wsl_when_other_ways_are_enabled() {
    let vm1 = VmId(Uuid::new_v4());
    let bus = VirtualWslBus::new(vm1);

    let (_state, _data_root, _cfg, _data, server, client) =
        spawn_server("wsl-no-silent-fallback", bus.windows_transport(), false).await;

    // Case 1: LAN listener enabled (bound to loopback so non-loopback
    // addresses are empty) alongside WSL serving, no Relays configured.
    client
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ServingPort { value: Some(0) })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(true) })
        .await
        .unwrap();
    let wsl_port = server
        .enable_wsl_serving(WslPortScope::WindowsHost { channel: "release" })
        .await
        .unwrap();
    assert_eq!(server.wsl_way(), Some(Way::Wsl { port: wsl_port }));

    // 1a. `--no-addresses` with no held Relays must report `NoRelayHeld`
    //     rather than silently issuing a `Way::Wsl` invite.
    let no_addresses = client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(
        no_addresses,
        InviteOfferAnswer::NothingToOffer {
            serving: None,
            why: vec![WayLeftOut::NoRelayHeld],
        },
        "`--no-addresses` must not silently fall back to Way::Wsl when LAN is enabled"
    );

    // 1b. Default offer when LAN listener is enabled but yields no offerable
    //     addresses (loopback-only) must report `ListenerLoopback` + `NoRelayHeld`
    //     rather than silently issuing `Way::Wsl`.
    let loopback_only = client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(
        loopback_only,
        InviteOfferAnswer::NothingToOffer {
            serving: None,
            why: vec![
                WayLeftOut::ListenerLoopback {
                    at: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                },
                WayLeftOut::NoRelayHeld,
            ],
        },
        "an enabled LAN listener that offers no addresses must not silently fall back to Way::Wsl"
    );

    // 1c. Explicit `--wsl` still issues `Way::Wsl`.
    let explicit_wsl = match client
        .offer_invite(OfferInviteRequest {
            addresses: false,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .unwrap()
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected explicit `--wsl` Invite to succeed, got {other:?}"),
    };
    assert_eq!(explicit_wsl.ways, vec![Way::Wsl { port: wsl_port }]);

    // Case 2: LAN listener disabled, Relay configured alongside WSL serving.
    client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .unwrap();
    client
        .mutate_setting(SettingMutation::ServingRelays {
            value: Some(vec!["https://relay.example.com".to_owned()]),
        })
        .await
        .unwrap();

    // 2a. `--no-relays` must report `ListenerOff` rather than silently issuing `Way::Wsl`.
    let no_relays = client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(
        no_relays,
        InviteOfferAnswer::NothingToOffer {
            serving: None,
            why: vec![WayLeftOut::ListenerOff],
        },
        "`--no-relays` must not silently fall back to Way::Wsl when a Relay is configured"
    );

    // 2b. Removing the Relay makes WSL truly the only enabled way, so default
    //     `offer_invite` (`wsl: None`) now auto-includes `Way::Wsl`.
    client
        .mutate_setting(SettingMutation::ServingRelays {
            value: Some(Vec::new()),
        })
        .await
        .unwrap();
    let wsl_only_invite = match client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .unwrap()
    {
        InviteOfferAnswer::Issued(offered) => offered.issued,
        other => panic!("expected WSL-only default Invite to succeed, got {other:?}"),
    };
    assert_eq!(wsl_only_invite.ways, vec![Way::Wsl { port: wsl_port }]);

    server.shutdown().await.unwrap();
}
