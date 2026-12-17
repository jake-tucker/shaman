//! Relays at plain `http://` addresses elsewhere than this machine's loopback,
//! which an earlier Shaman took and stored, and this one reaches none of
//! (ADR-0105): what was stored still loads, reads as what to do about it, is
//! dialled and told to nobody, and goes when its user removes it.

use http_body_util::Full;
use hyper::{Request, StatusCode};
use serde_json::json;
use shaman::protocol::{
    InviteOfferAnswer, InviteRelays, IssueInviteRequest, OfferInviteRequest, RemoteStatus, Way,
    WayLeftOut,
};

use super::{
    pair_back::hostile,
    pairing::{REMOTE, RemoteApi},
    *,
};

/// What every surface says of such an address.
const SAID: &str = "non-loopback relay addresses must use https://";

/// A Relay's address nothing stored holds a Login at, and no test dials.
const SECURE: &str = "https://relay.example.test";

/// A plain `http://` address that is not one of the loopback's own, yet reaches
/// a listener there: so a Server that dialled it would be seen to.
struct PlainElsewhere {
    address: String,
    /// At one port of each loopback this machine has, so a dial is seen by
    /// whichever its address leads to first.
    listeners: Vec<tokio::net::TcpListener>,
}

impl PlainElsewhere {
    /// Finds such an address by dialling each that may be one. Windows carries
    /// the first two nowhere; anywhere, the last leads to one loopback or the
    /// other.
    async fn start() -> Self {
        let (listeners, port) = listen_at_every_loopback().await;
        for host in ["[::ffff:7f00:1]", "0.0.0.0", "localhost."] {
            let authority = format!("{host}:{port}");
            let arriving = async {
                tokio::net::TcpStream::connect(&authority).await.ok()?;
                accepted(&listeners).await.ok()
            };
            if let Ok(Some(_)) = timeout(Duration::from_secs(2), arriving).await {
                return Self {
                    address: format!("http://{authority}"),
                    listeners,
                };
            }
        }
        panic!("no address elsewhere reaches the loopback, so a dial could not be seen");
    }

    /// Fails if anything connects within a span far longer than the Server's
    /// injected retry backoff.
    async fn assert_never_dialled(&self) {
        let dialled = timeout(Duration::from_millis(100), accepted(&self.listeners)).await;
        assert!(dialled.is_err(), "the Relay was dialled by plain HTTP");
    }
}

/// Listeners at one port of the IPv4 loopback and, where this machine has it,
/// of the IPv6 one, and that port. Windows dials a name that is both by IPv6
/// first, and spends two seconds finding nothing listening there.
async fn listen_at_every_loopback() -> (Vec<tokio::net::TcpListener>, u16) {
    use std::net::{Ipv4Addr, Ipv6Addr};

    for _ in 0..16 {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("listen where a dial would arrive");
        let port = listener.local_addr().unwrap().port();
        match tokio::net::TcpListener::bind((Ipv6Addr::LOCALHOST, port)).await {
            Ok(by_ipv6) => return (vec![listener, by_ipv6], port),
            // Another test's, or this machine's own: another port is free.
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {}
            Err(_) => return (vec![listener], port),
        }
    }
    panic!("no port is free at both loopbacks");
}

/// The next connection any of `listeners` takes.
async fn accepted(listeners: &[tokio::net::TcpListener]) -> std::io::Result<()> {
    let accepting = listeners.iter().map(|listener| Box::pin(listener.accept()));
    let (accepted, _, _) = futures_util::future::select_all(accepting).await;
    accepted.map(drop)
}

impl TestServer {
    /// Stops the Server, has `edit` write what it stored as `file` again, as
    /// an earlier Shaman would have left it, and starts it.
    pub(super) async fn restart_having_stored(
        &mut self,
        file: &str,
        edit: impl FnOnce(&mut serde_json::Value),
    ) {
        self.server
            .take()
            .expect("the Server is running")
            .shutdown()
            .await
            .expect("stop the Server");
        let path = self.config.data_dir().join(file);
        let mut stored = std::fs::read(&path).map_or_else(
            |_| json!([]),
            |bytes| serde_json::from_slice(&bytes).expect("decode what is stored"),
        );
        edit(&mut stored);
        std::fs::create_dir_all(self.config.data_dir()).expect("make the data directory");
        std::fs::write(&path, stored.to_string()).expect("write what is stored");
        let (server, client) = run_server(
            &self.config,
            &self.timings,
            &self.provider,
            self.state.path(),
            &self.channel,
        )
        .await;
        self.server = Some(server);
        self.client = client;
    }
}

#[tokio::test]
async fn a_stored_plain_relay_elsewhere_is_kept_undialled_and_offered_to_nobody_until_removed() {
    let elsewhere = PlainElsewhere::start().await;
    let plain = elsewhere.address.clone();
    let relay = TestRelay::start().await;
    let (mut workstation, laptop) =
        super::pairing::serving_through(&relay, "plain-stored", relay_timings()).await;
    let invite = workstation.invite(vec![Way::Relay(relay.address())]).await;
    laptop.redeem_as(invite, REMOTE).await.expect("pair");

    // One whose Login stood, and one the Relay had come to refuse: either
    // Served through.
    let lapsed = "http://relay.example.test";
    workstation
        .restart_having_stored("relays.json", |stored| {
            for (address, login_needed) in [(plain.as_str(), false), (lapsed, true)] {
                stored.as_array_mut().unwrap().insert(
                    0,
                    json!({
                        "address": address,
                        "logged_in": true,
                        "login_needed": login_needed,
                        "serve_through": true,
                    }),
                );
            }
        })
        .await;

    workstation
        .wait_for_state(&relay.address(), RelayState::LoggedIn)
        .await;
    for address in [plain.as_str(), lapsed] {
        let kept = workstation.relay(address).await.expect("the entry is kept");
        assert_eq!(kept.state, RelayState::Unreachable, "{kept:?}");
        let why = kept.unreachable.expect("it says why").message;
        assert!(why.contains(SAID) && why.contains("remove"), "{why}");
        assert!(!kept.serve_through, "nothing is Served through it");
    }
    let refused = workstation
        .client
        .begin_relay_login(&plain)
        .await
        .expect_err("no login is begun there");
    assert_eq!(error_code(&refused), SessionErrorCode::InvalidRelayAddress);
    assert_eq!(super::pairing::error_message(&refused), SAID);

    // It is in no Invite, however it is asked for, and a Peer is told of the
    // others alone.
    workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![Way::Relay(
            plain.clone(),
        )]))
        .await
        .expect_err("an Invite offers no such Relay");
    // Read as the workstation says it, since a Peer of this build would pass
    // over a telling that held such an address.
    let (status, told) = hostile(&laptop, &workstation)
        .await
        .ask_first_line(
            Request::builder()
                .uri("/v1/pairing/updates")
                .header("x-shaman-protocol-version", PROTOCOL_VERSION)
                .body(Full::new(axum::body::Bytes::new()))
                .unwrap(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let told: serde_json::Value = serde_json::from_slice(&told).unwrap();
    assert_eq!(told["relays"], json!([relay.address()]));
    assert_eq!(
        told["capabilities"],
        json!([
            "sessions:read",
            "sessions:operate",
            "filesystem:read",
            "usage:read",
            "forge:read",
            "forge:write",
            "agents:remote",
        ])
    );
    assert_eq!(told["posture_ceiling"], "unrestricted");
    laptop.wait_for_remote(RemoteStatus::Available).await;
    elsewhere.assert_never_dialled().await;

    for address in [plain.as_str(), lapsed] {
        let removal = workstation
            .client
            .remove_relay(address)
            .await
            .expect("remove the entry by its address as it stands");
        assert_eq!(removal.address, address);
        assert!(
            removal.held_login && removal.address_unusable && !removal.acknowledged,
            "its Relay was asked nothing, and may hold the Login yet: {removal:?}"
        );
        assert!(workstation.relay(address).await.is_none());
    }
    elsewhere.assert_never_dialled().await;
    workstation.restart().await;
    assert_eq!(
        workstation.client.list_relays().await.unwrap().relays.len(),
        1,
        "what was removed stays removed"
    );

    workstation.shutdown().await;
    laptop.shutdown().await;
}

/// `shaman serve invite` offering every Relay held leaves such a one out,
/// saying so, and offers the rest.
#[tokio::test]
async fn an_invite_of_every_relay_leaves_a_stored_plain_one_out() {
    let relay = TestRelay::start().await;
    let (mut workstation, laptop) =
        super::pairing::serving_through(&relay, "plain-every", relay_timings()).await;
    let plain = "http://relay.example.test";
    workstation
        .restart_having_stored("relays.json", |stored| {
            stored.as_array_mut().unwrap().push(json!({
                "address": plain,
                "logged_in": true,
                "login_needed": false,
                "serve_through": true,
            }));
        })
        .await;
    workstation
        .wait_for_state(&relay.address(), RelayState::LoggedIn)
        .await;

    let answer = workstation
        .client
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
    let InviteOfferAnswer::Issued(offered) = answer else {
        panic!("{answer:?}");
    };
    assert_eq!(offered.issued.ways, [Way::Relay(relay.address())]);
    assert_eq!(
        offered.left_out,
        [WayLeftOut::RelayAddressUnusable {
            address: plain.to_owned()
        }]
    );
    assert!(offered.not_answering.is_empty());

    workstation.shutdown().await;
    laptop.shutdown().await;
}

#[tokio::test]
async fn a_pairing_stored_with_a_plain_relay_way_stands_and_is_reached_by_its_others() {
    let elsewhere = PlainElsewhere::start().await;
    let plain = elsewhere.address.clone();
    let workstation = TestServer::start("plain-way-workstation").await;
    let mut laptop = TestServer::start("plain-way-laptop").await;
    workstation.serve().await;
    let direct = workstation.way();
    let invite = workstation.invite(vec![direct.clone()]).await;
    laptop.redeem_as(invite, REMOTE).await.expect("pair");

    let ways = [
        Way::Relay(plain.clone()),
        Way::Relay(SECURE.to_owned()),
        direct.clone(),
    ];
    // The laptop holds a Login at that Relay too, as it did to pair there.
    let login = json!({ "address": plain, "logged_in": true, "login_needed": false });
    std::fs::write(
        laptop.config.data_dir().join("relays.json"),
        json!([login]).to_string(),
    )
    .unwrap();
    laptop
        .restart_having_stored("remotes.json", |stored| {
            stored[0]["ways"] = serde_json::to_value(&ways).unwrap();
            stored[0]["answered"] = json!([ways[0]]);
        })
        .await;

    assert_eq!(
        laptop.remote_ways().await,
        ways,
        "every way is kept, as it was written"
    );
    let sessions = RemoteApi::of(&laptop)
        .get("/v1/sessions")
        .send()
        .await
        .unwrap();
    assert!(sessions.status().is_success(), "{}", sessions.status());

    // With no other way left, the Pairing stands, out of reach.
    laptop
        .restart_having_stored("remotes.json", |stored| {
            stored[0]["ways"] = json!([ways[0]]);
            stored[0]["answered"] = json!([ways[0]]);
            stored[0].as_object_mut().unwrap().remove("direct_ways");
        })
        .await;
    let health = laptop.client.probe_remote(REMOTE).await.unwrap();
    assert_eq!(health.status, RemoteStatus::Unavailable, "{health:?}");
    assert_eq!(laptop.remote_ways().await, [Way::Relay(plain)]);
    elsewhere.assert_never_dialled().await;

    laptop.shutdown().await;
    workstation.shutdown().await;
}
