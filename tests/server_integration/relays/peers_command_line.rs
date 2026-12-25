//! `shaman serve peers`, and what `shaman serve invite` grants, through the real
//! binary against the Server it starts as a Client would, paired with Servers
//! run here, as [`super::command_line`] runs the rest of `shaman serve`.

use serde_json::{Value, json};
use shaman::{
    cli,
    protocol::{IssueInviteRequest, IssuedInvite, Way},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use super::{
    TestRelay, TestServer,
    command_line::{Machine, said, wait_for_a_machine_waiting},
    pairing::REMOTE,
};
use crate::support::{loopback_client, read_runtime_descriptor};

const FAILED: i32 = cli::FAILED as i32;
const BAD_COMMAND_LINE: i32 = cli::BAD_COMMAND_LINE as i32;

const OPERATE: [&str; 6] = [
    "sessions:read",
    "sessions:operate",
    "filesystem:read",
    "usage:read",
    "forge:read",
    "forge:write",
];

impl Machine {
    /// Asks this machine's running Server at `path` itself, as a Client would.
    async fn ask(&self, method: reqwest::Method, path: &str, body: &Value) -> reqwest::Response {
        let descriptor = read_runtime_descriptor(
            self.servers
                .state_dir()
                .join(self.channel)
                .join("runtime.json"),
        );
        let answer = loopback_client()
            .request(method, format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(body)
            .send()
            .await
            .expect("ask the Server");
        assert!(answer.status().is_success(), "{path}: {}", answer.status());
        answer
    }

    /// An Invite to this machine through `relay_address` (a local loopback
    /// HTTP Relay), turning Serving on if needed without exposing any direct
    /// loopback address.
    async fn invite_via(&self, relay_address: &str) -> String {
        self.succeed(&["serve", "peers"]).await;
        let post = reqwest::Method::POST;
        self.ask(post.clone(), "/v1/pairing/serving", &Value::Null)
            .await;
        let offering = IssueInviteRequest::offering(vec![Way::Relay(relay_address.to_owned())]);
        let issued = self
            .ask(
                post,
                "/v1/pairing/invites",
                &serde_json::to_value(offering).unwrap(),
            )
            .await;
        issued.json::<IssuedInvite>().await.unwrap().invite.0
    }

    /// A Server on another machine, paired with this one through `relay`.
    async fn paired_via(&self, relay: &TestRelay, channel: &str) -> TestServer {
        let address = relay.address();
        let other = TestServer::start(channel).await;
        other.client.add_relay(address.clone()).await.unwrap();
        other.log_in(relay, "1", "octocat").await;
        let invite = self.invite_via(&address).await;
        wait_for_a_machine_waiting(&other, &address).await;
        other.redeem_as(invite, REMOTE).await.expect("pair");
        other
    }

    /// `shaman serve peers --json`, parsed.
    async fn peers(&self) -> Vec<Value> {
        let output = self.succeed(&["serve", "peers", "--json"]).await;
        let listing: Value = serde_json::from_slice(&output.stdout).expect("the listing is JSON");
        listing["peers"].as_array().expect("it lists peers").clone()
    }

    /// The one Peer `shaman serve peers update laptop --json` prints.
    async fn updated(&self, arguments: &[&str]) -> Value {
        let arguments = [&["serve", "peers", "update", "laptop", "--json"], arguments].concat();
        let output = self.succeed(&arguments).await;
        serde_json::from_slice(&output.stdout).expect("the peer is JSON")
    }

    /// Stops the Server, has each Peer it stored go by the one of `names` in
    /// its place, as machines of their own names would, and leaves the next
    /// command to start it.
    async fn name_its_peers(&self, names: &[&str]) {
        self.succeed(&["server", "stop"]).await;
        let path = shaman::server::ServerConfig::new(self.servers.state_dir(), self.channel)
            .expect("configure the Server")
            .data_dir()
            .join("peers.json");
        let mut stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let peers = stored.as_array_mut().unwrap();
        assert_eq!(peers.len(), names.len());
        for (peer, name) in peers.iter_mut().zip(names) {
            peer["name"] = json!(name);
        }
        std::fs::write(&path, stored.to_string()).unwrap();
    }
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .expect("a list")
        .iter()
        .map(|value| value.as_str().expect("of strings"))
        .collect()
}

#[tokio::test]
async fn an_invite_grants_what_its_flags_say_and_says_it_in_json() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("invite-grants");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    for (arguments, capabilities, ceiling) in [
        (&[][..], &OPERATE[..], "routine"),
        (&["--preset", "observe"], &["sessions:read"], "ask"),
        (
            &["--preset", "full", "--posture-ceiling", "contained"],
            &[
                "sessions:read",
                "sessions:operate",
                "filesystem:read",
                "usage:read",
                "forge:read",
                "forge:write",
                "agents:remote",
            ],
            "contained",
        ),
        (&["--posture-ceiling", "ask"], &OPERATE, "ask"),
        (
            &[
                "--capability",
                "usage:read",
                "--capability",
                "sessions:read",
            ],
            &["sessions:read", "usage:read"],
            "routine",
        ),
        (
            &[
                "--capability",
                "filesystem:read",
                "usage:read",
                "--posture-ceiling",
                "unrestricted",
            ],
            &["filesystem:read", "usage:read"],
            "unrestricted",
        ),
    ] {
        let arguments = [&["serve", "invite", "--json"], arguments].concat();
        let issued = machine.succeed(&arguments).await;
        let issued: Value = serde_json::from_slice(&issued.stdout).expect("the invite is JSON");
        assert_eq!(
            strings(&issued["capabilities"]),
            capabilities,
            "{arguments:?}"
        );
        assert_eq!(issued["posture_ceiling"], ceiling, "{arguments:?}");
        assert!(issued.get("preset").is_none(), "{issued}");
    }

    let plain = machine
        .succeed(&["serve", "invite", "--preset", "observe"])
        .await;
    assert!(
        said(&plain.stderr).contains("Access for whoever redeems it: Observe · ask"),
        "{}",
        said(&plain.stderr)
    );
    let laptop = TestServer::start("invite-grants-laptop").await;
    laptop.log_in(&relay, "1", "octocat").await;
    wait_for_a_machine_waiting(&laptop, &address).await;
    laptop
        .redeem_as(said(&plain.stdout).trim(), REMOTE)
        .await
        .expect("pair");
    let peer = machine.peers().await.remove(0);
    assert_eq!(strings(&peer["capabilities"]), ["sessions:read"]);
    assert_eq!(peer["posture_ceiling"], "ask");
    laptop.shutdown().await;
}

#[tokio::test]
async fn a_command_line_naming_peers_or_grants_badly_exits_two_and_starts_no_server() {
    let machine = Machine::new("peers-command-line");
    let peers = |arguments: &[&'static str]| [&["serve", "peers"], arguments].concat();
    for (bad, says) in [
        (
            vec![
                "serve",
                "invite",
                "--preset",
                "full",
                "--capability",
                "usage:read",
            ],
            "cannot be used with",
        ),
        (vec!["serve", "invite", "--preset", "paused"], "operate"),
        (
            vec!["serve", "invite", "--capability", "terminal:open"],
            "agents:remote",
        ),
        (
            vec!["serve", "invite", "--posture-ceiling", "unknown"],
            "unrestricted",
        ),
        (peers(&["--json", "list"]), ""),
        (peers(&["remove"]), "required"),
        (peers(&["remove", "laptop", "--all", "--yes"]), "cannot"),
        (peers(&["remove", "laptop", "--yes"]), "cannot"),
        (peers(&["remove", "--all"]), "--yes"),
        (peers(&["revoke", "--all"]), "--yes"),
        (peers(&["update"]), "PEER"),
        (peers(&["update", "laptop"]), "nothing to change"),
        (peers(&["update", "laptop", "--json"]), "nothing to change"),
        (
            peers(&[
                "update",
                "laptop",
                "--preset",
                "full",
                "--capability",
                "usage:read",
            ]),
            "cannot",
        ),
        (
            peers(&[
                "update",
                "laptop",
                "--clear-capabilities",
                "--add-capability",
                "usage:read",
            ]),
            "cannot",
        ),
        (
            peers(&[
                "update",
                "laptop",
                "--capability",
                "usage:read",
                "--remove-capability",
                "usage:read",
            ]),
            "cannot",
        ),
        (
            peers(&[
                "update",
                "laptop",
                "--capability",
                "usage:read",
                "--clear-capabilities",
            ]),
            "cannot",
        ),
        (
            peers(&[
                "update",
                "laptop",
                "--add-capability",
                "usage:read",
                "--remove-capability",
                "usage:read",
            ]),
            "both name usage:read",
        ),
    ] {
        let refused = machine.exits(BAD_COMMAND_LINE, &bad).await;
        let told = said(&refused.stderr);
        assert!(told.contains(says), "{bad:?}: {told}");
        assert!(refused.stdout.is_empty(), "{bad:?}");
    }
    assert_eq!(
        machine.servers.servers_running(),
        0,
        "none of those needed a Server"
    );

    let help = said(&machine.succeed(&["serve", "peers", "--help"]).await.stdout);
    for word in ["list", "remove", "update", "Exit status"] {
        assert!(help.contains(word), "{word}: {help}");
    }
    assert!(!help.contains("revoke"), "there is one word for it: {help}");
}

#[tokio::test]
async fn peers_are_listed_meant_by_name_or_fingerprint_and_removed() {
    let machine = Machine::new("peers-removed");
    let empty = machine.succeed(&["serve", "peers"]).await;
    assert_eq!(
        said(&empty.stdout).lines().collect::<Vec<_>>(),
        ["Serving is off, so no peer can reach this server"]
    );
    assert!(said(&empty.stderr).contains("no peer"));
    let empty = machine.succeed(&["serve", "peers", "list", "--json"]).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&empty.stdout).unwrap(),
        json!({ "serving": false, "peers": [] })
    );

    let relay = TestRelay::start().await;
    let relay_address = relay.address();
    machine.log_in(&relay, &relay_address).await;
    machine
        .succeed(&["relay", "serve-through", &relay_address, "on"])
        .await;
    let mut others = Vec::new();
    for channel in ["peers-removed-a", "peers-removed-b", "peers-removed-c"] {
        others.push(machine.paired_via(&relay, channel).await);
    }
    let listed = machine.succeed(&["serve", "peers", "--json"]).await;
    let spelled_out = machine.succeed(&["serve", "peers", "list", "--json"]).await;
    let [listed, spelled_out]: [Value; 2] =
        [listed, spelled_out].map(|output| serde_json::from_slice(&output.stdout).unwrap());
    assert_eq!(listed["serving"], true);
    let mut fingerprints = Vec::new();
    for (peer, again) in listed["peers"]
        .as_array()
        .unwrap()
        .iter()
        .zip(spelled_out["peers"].as_array().unwrap())
    {
        assert_eq!(
            peer.as_object()
                .unwrap()
                .keys()
                // Given only while the peer holds a connection, which one that
                // has just paired may still be closing.
                .filter(|key| *key != "active_paths")
                .collect::<Vec<_>>(),
            [
                "name",
                "fingerprint",
                "connected",
                "behind",
                "capabilities",
                "posture_ceiling",
                "paired_at",
                "last_seen_at",
            ],
            "the shape the docs show"
        );
        assert_eq!(peer["fingerprint"], again["fingerprint"]);
        assert_eq!(peer["behind"], false);
        assert_eq!(strings(&peer["capabilities"]), OPERATE);
        for at in ["paired_at", "last_seen_at"] {
            OffsetDateTime::parse(peer[at].as_str().unwrap(), &Rfc3339)
                .unwrap_or_else(|error| panic!("{at} is a moment: {error}: {peer}"));
        }
        fingerprints.push(peer["fingerprint"].as_str().unwrap().to_owned());
    }
    assert_eq!(fingerprints.len(), 3);

    // One goes by what another's fingerprint begins with.
    let prefix = &fingerprints[2][..6];
    machine.name_its_peers(&["Laptop", prefix, "shelf"]).await;
    let plain = said(&machine.succeed(&["serve", "peers"]).await.stdout);
    for line in [
        "Serving is on",
        "Laptop",
        &format!("  Fingerprint {}", fingerprints[0]),
    ] {
        assert!(plain.lines().any(|said| said == line), "{line}: {plain}");
    }
    assert!(plain.contains("Operate · routine"), "{plain}");

    for unknown in ["tablet", &fingerprints[0][..5], "Lap"] {
        let refused = machine
            .exits(FAILED, &["serve", "peers", "remove", unknown])
            .await;
        assert!(said(&refused.stderr).contains("no peer"));
    }
    let ambiguous = machine
        .exits(FAILED, &["serve", "peers", "remove", prefix])
        .await;
    let told = said(&ambiguous.stderr);
    for (name, fingerprint) in [(prefix, &fingerprints[1]), ("shelf", &fingerprints[2])] {
        let line = format!("  {name} ({})", &fingerprint[..8]);
        assert!(told.lines().any(|said| said == line), "{line}: {told}");
    }
    assert!(!told.contains("Laptop"), "{told}");
    assert_eq!(machine.peers().await.len(), 3, "nothing was removed");

    let removed = machine
        .succeed(&["serve", "peers", "remove", "LAPTOP"])
        .await;
    assert!(
        said(&removed.stderr).contains("Removed Laptop"),
        "{}",
        said(&removed.stderr)
    );
    assert!(removed.stdout.is_empty());
    let upper = fingerprints[2][..9].to_uppercase();
    machine.succeed(&["serve", "peers", "revoke", &upper]).await;
    let left = machine.peers().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["fingerprint"], fingerprints[1].as_str());

    let standing = machine.invite_via(&relay_address).await;
    let all = &["serve", "peers", "remove", "--all", "--yes"];
    let told = said(&machine.succeed(all).await.stderr);
    assert!(
        told.contains("Removed") && told.contains("can no longer be redeemed"),
        "{told}"
    );
    assert!(machine.peers().await.is_empty());
    let told = said(&machine.succeed(all).await.stderr);
    assert!(told.contains("no peer to remove"), "{told}");
    assert!(!told.contains("redeemed"), "none stood: {told}");
    let fresh = TestServer::start("peers-removed-d").await;
    fresh.client.add_relay(relay_address.clone()).await.unwrap();
    fresh.log_in(&relay, "1", "octocat").await;
    fresh
        .redeem_as(standing, REMOTE)
        .await
        .expect_err("it was discarded");
    assert!(
        said(&machine.succeed(&["serve", "peers"]).await.stdout).contains("Serving is on"),
        "Serving stays as it was"
    );

    fresh.shutdown().await;
    for other in others {
        other.shutdown().await;
    }
}

#[tokio::test]
async fn what_a_peer_may_do_is_changed_whole_or_in_part_and_said_in_json() {
    let relay = TestRelay::start().await;
    let relay_address = relay.address();
    let machine = Machine::new("peers-updated");
    machine.log_in(&relay, &relay_address).await;
    machine
        .succeed(&["relay", "serve-through", &relay_address, "on"])
        .await;
    let laptop = machine.paired_via(&relay, "peers-updated-laptop").await;
    machine.name_its_peers(&["laptop"]).await;

    const AGENTS: &str = "agents:remote";
    const READ: &str = "sessions:read";
    const USAGE: &str = "usage:read";
    for (arguments, capabilities, ceiling) in [
        (
            &["--add-capability", AGENTS][..],
            &[&OPERATE[..], &[AGENTS]].concat()[..],
            "routine",
        ),
        (
            &["--posture-ceiling", "contained"],
            &[&OPERATE[..], &[AGENTS]].concat(),
            "contained",
        ),
        (
            &[
                "--remove-capability",
                AGENTS,
                "--remove-capability",
                "filesystem:read",
            ],
            &[READ, "sessions:operate", USAGE, "forge:read", "forge:write"],
            "contained",
        ),
        (&["--capability", USAGE, READ], &[READ, USAGE], "contained"),
        (&["--clear-capabilities"], &[], "contained"),
        (&["--add-capability", READ], &[READ], "contained"),
        (&["--preset", "operate"], &OPERATE, "routine"),
        (
            &[
                "--preset",
                "observe",
                "--add-capability",
                USAGE,
                "--posture-ceiling",
                "routine",
            ],
            &[READ, USAGE],
            "routine",
        ),
    ] {
        let updated = machine.updated(arguments).await;
        assert_eq!(
            strings(&updated["capabilities"]),
            capabilities,
            "{arguments:?}"
        );
        assert_eq!(updated["posture_ceiling"], ceiling, "{arguments:?}");
        assert!(updated.get("preset").is_none(), "{updated}");
    }

    let fingerprint = machine.peers().await[0]["fingerprint"].clone();
    let plain = machine
        .succeed(&[
            "serve",
            "peers",
            "update",
            fingerprint.as_str().unwrap(),
            "--preset",
            "full",
        ])
        .await;
    assert!(plain.stdout.is_empty());
    assert!(said(&plain.stderr).contains("Access: Full"));
    let stopped = machine
        .succeed(&["serve", "peers", "update", "laptop", "--clear-capabilities"])
        .await;
    let told = said(&stopped.stderr);
    assert!(
        told.contains("Access: Paused") && told.contains("stopped"),
        "{told}"
    );
    let peer = machine.peers().await.remove(0);
    assert_eq!(peer["capabilities"], json!([]));
    assert_eq!(peer["posture_ceiling"], "unrestricted", "left as it was");

    machine
        .exits(
            FAILED,
            &["serve", "peers", "update", "tablet", "--preset", "full"],
        )
        .await;
    laptop.shutdown().await;
}
