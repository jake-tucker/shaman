//! `shaman relay` and `shaman serve`, through the real binary, against a real
//! Server it starts as a Client would and a real Relay whose identity provider
//! the test scripts.
//!
//! Nothing here reaches the real user's Server. Each machine is its own state
//! directory, config root, home and Channel, keeps its identity key in a file
//! and Serves on a port of the system's choosing, on loopback unless a test says
//! why not, and everything launched against it goes with it.

use std::{
    path::{Path, PathBuf},
    process::{Output, Stdio},
};

use serde_json::{Value, json};
use shaman::cli;
use shaman::managed_client::ManagedEvent;
use shaman::protocol::{
    IdentityBlastRadius, IdentityProblemDisposition, InviteOfferAnswer, InviteRelays,
    InviteStanding, InviteState, IssueInviteRequest, OfferInviteRequest, RedeemInviteRequest,
    RelayLoginLead, RelayLoginOutcome, RelayLoginStanding, RelayMachinesAnswer, ServingChange,
    SessionError, SessionErrorCode, SettingMutation, Way, WayLeftOut,
};
use shaman::server::ServerTimings;
use shaman_relay::{SCRIPTED_VERIFICATION_URI, ScriptedProvider};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStdout, Command},
    time::{Duration, timeout},
};

use super::{TestRelay, TestServer};
use crate::support::{PROGRESS_DEADLINE, detached_servers::DetachedServers};

/// How the commands exit, as `docs/relay/README.md` says.
const SUCCESS: i32 = cli::SUCCESS as i32;
const FAILED: i32 = cli::FAILED as i32;
const BAD_COMMAND_LINE: i32 = cli::BAD_COMMAND_LINE as i32;
const REMOVAL_UNCONFIRMED: i32 = cli::REMOVAL_UNCONFIRMED as i32;
const LOGIN_REFUSED: i32 = cli::LOGIN_REFUSED as i32;
const LOGIN_LAPSED: i32 = cli::LOGIN_LAPSED as i32;
#[cfg(unix)]
const INTERRUPTED: i32 = cli::INTERRUPTED as i32;

/// A machine with no one at its screen: a home and a Channel of its own, whose
/// Config Document has it Serve on a loopback port of the system's choosing, so
/// that no test takes a port from another or from the Server on this machine.
pub(super) struct Machine {
    // Declared first, so what it launched is gone before anything else is.
    pub(super) servers: DetachedServers,
    pub(super) channel: &'static str,
}

impl Machine {
    pub(super) fn new(channel: &'static str) -> Self {
        let machine = Self {
            servers: DetachedServers::new(),
            channel,
        };
        std::fs::create_dir_all(machine.config_root()).expect("create the config root");
        machine.pin(json!({ "serving": { "port": 0, "bindAddress": "127.0.0.1" } }));
        machine
    }

    fn config_root(&self) -> PathBuf {
        self.servers.state_dir().join("config")
    }

    fn document(&self) -> PathBuf {
        self.config_root().join("shaman.jsonc")
    }

    /// Has the Config Document say `settings`, as a hand or a rollout would.
    fn pin(&self, settings: Value) {
        std::fs::write(self.document(), settings.to_string()).expect("write the Config Document");
    }

    /// `program` as this machine runs it, knowing nothing of the real user's.
    fn isolated(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command =
            self.servers
                .isolated_on_channel(program, self.channel, &self.config_root());
        command
            .env("USERPROFILE", self.servers.state_dir())
            .env("NO_PROXY", "127.0.0.1,localhost");
        command
    }

    /// `shaman <arguments>` on this machine, as a script there would run it.
    fn shaman(&self, arguments: &[&str]) -> Command {
        let mut command = self.isolated(env!("CARGO_BIN_EXE_shaman"));
        command.args(arguments);
        command
    }

    async fn run(&self, arguments: &[&str]) -> Output {
        timeout(PROGRESS_DEADLINE * 2, self.shaman(arguments).output())
            .await
            .unwrap_or_else(|_| panic!("`shaman {arguments:?}` did not settle"))
            .expect("run shaman")
    }

    /// Runs `shaman <arguments>`, failing the test should it not succeed.
    pub(super) async fn succeed(&self, arguments: &[&str]) -> Output {
        let output = self.run(arguments).await;
        assert_eq!(
            output.status.code(),
            Some(SUCCESS),
            "`shaman {arguments:?}` failed: {}",
            said(&output.stderr)
        );
        output
    }

    /// Runs `shaman <arguments>`, failing the test should it not exit `code`.
    pub(super) async fn exits(&self, code: i32, arguments: &[&str]) -> Output {
        let output = self.run(arguments).await;
        assert_eq!(
            output.status.code(),
            Some(code),
            "`shaman {arguments:?}` exited otherwise: {}{}",
            said(&output.stdout),
            said(&output.stderr)
        );
        output
    }

    /// `shaman relay list --json`, parsed.
    async fn listing(&self) -> Value {
        let output = self.succeed(&["relay", "list", "--json"]).await;
        serde_json::from_slice(&output.stdout).expect("the listing is JSON")
    }

    /// Waits for the Relay at `address` to read `state` in the listing.
    async fn wait_for_state(&self, address: &str, state: &str) {
        let reading = timeout(PROGRESS_DEADLINE * 2, async {
            loop {
                let listing = self.listing().await;
                let reads = listing["relays"]
                    .as_array()
                    .expect("the listing lists its Relays")
                    .iter()
                    .any(|relay| relay["address"] == address && relay["state"] == state);
                if reads {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        });
        reading
            .await
            .unwrap_or_else(|_| panic!("the Relay at {address} never read {state}"));
    }

    /// `shaman relay login <address>`, under way, its streams piped.
    fn begin_login(&self, address: &str) -> Child {
        self.shaman(&["relay", "login", address])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run shaman relay login")
    }

    /// Adds the Relay at `address` and logs in there through the command line,
    /// the Relay approving it as `octocat`.
    pub(super) async fn log_in(&self, relay: &TestRelay, address: &str) {
        self.succeed(&["relay", "add", address]).await;
        let mut login = self.begin_login(address);
        let (_, code) = shown_login(&mut login).await;
        relay.approve(&code, "1", "octocat");
        let output = settled(login).await;
        assert_eq!(
            output.status.code(),
            Some(SUCCESS),
            "{}",
            said(&output.stderr)
        );
    }

    /// Every Log this machine's Servers have written, as one text.
    fn logs(&self) -> String {
        let channel_dir = self.servers.state_dir().join(self.channel);
        let mut logs = String::new();
        let mut read = |path: &Path| {
            if let Ok(log) = std::fs::read_to_string(path) {
                logs.push_str(&log);
            }
        };
        read(&channel_dir.join("server.log"));
        for entry in std::fs::read_dir(channel_dir.join("log"))
            .into_iter()
            .flatten()
            .flatten()
        {
            read(&entry.path());
        }
        logs
    }
}

pub(super) fn said(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Reads the line `shaman relay login` printed on standard output, answering the
/// address and the code it says.
async fn shown_login(login: &mut Child) -> (String, String) {
    let stdout = login.stdout.as_mut().expect("standard output is piped");
    let mut lines = BufReader::new(stdout).lines();
    let line = timeout(PROGRESS_DEADLINE * 2, lines.next_line())
        .await
        .expect("the login shows where to go before anything is done there")
        .expect("read standard output")
        .expect("the login says where to go");
    parsed_login(&line)
}

/// The address and the code a login's line says, as the docs say it does.
fn parsed_login(line: &str) -> (String, String) {
    let (address, code) = line
        .strip_prefix("Visit ")
        .and_then(|line| line.split_once(" and enter the code "))
        .unwrap_or_else(|| panic!("not a login's line: {line}"));
    (address.to_owned(), code.to_owned())
}

/// Waits for `shaman relay login` to end.
async fn settled(login: Child) -> Output {
    timeout(PROGRESS_DEADLINE * 2, login.wait_with_output())
        .await
        .expect("the login's command ends with the login")
        .expect("wait for shaman relay login")
}

/// The ways of an Invite as `--json` lists them, each as `kind address`.
fn ways_of(invite: &Value) -> Vec<String> {
    invite["ways"]
        .as_array()
        .expect("an Invite lists its ways")
        .iter()
        .map(|way| {
            format!(
                "{} {}",
                way["kind"].as_str().unwrap(),
                way["address"].as_str().unwrap()
            )
        })
        .collect()
}

/// Waits for a Server the Client of `server` is logged in beside to be waiting
/// at the Relay at `address`, so an Invite offering it can be redeemed.
pub(super) async fn wait_for_a_machine_waiting(server: &TestServer, address: &str) {
    timeout(PROGRESS_DEADLINE * 2, async {
        loop {
            if let RelayMachinesAnswer::Listed { machines, .. } = server
                .client
                .list_relay_machines(address)
                .await
                .expect("ask the Relay for its machines")
                .answer
                && machines.iter().any(|machine| machine.waiting)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the machine comes to wait at the Relay");
}

/// The set-up `docs/relay/README.md` shows, command for command: from nothing to
/// an Invite that redeems in `/pair`, by the route `/pair` redeems through.
#[tokio::test]
async fn a_headless_machine_goes_from_nothing_to_an_invite_that_redeems() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("headless");

    machine.succeed(&["relay", "add", &address]).await;

    let mut login = machine.begin_login(&address);
    let (visit, code) = shown_login(&mut login).await;
    assert_eq!(visit, SCRIPTED_VERIFICATION_URI);
    relay.approve(&code, "1", "octocat");
    let logged_in = settled(login).await;
    assert_eq!(logged_in.status.code(), Some(SUCCESS));
    let told = said(&logged_in.stderr);
    assert!(
        told.contains(&format!("Logged in at {address} as octocat")),
        "{told}"
    );

    let served_through = machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    let told = said(&served_through.stderr);
    assert!(told.contains("reachable through this relay"), "{told}");
    assert!(
        told.contains("once serving is on"),
        "Serving is not on yet: {told}"
    );

    let issued = machine
        .succeed(&["serve", "invite", "--no-addresses"])
        .await;
    let told = said(&issued.stderr);
    assert!(told.contains("Serving is now on"), "{told}");
    let offers = told.find(&format!("It offers Relay {address}"));
    let lasts = told.find("It can be redeemed once");
    assert!(
        offers.is_some() && lasts.is_some() && offers < lasts,
        "what it offers, then how long: {told}"
    );
    let invite = said(&issued.stdout);
    let invite = invite
        .strip_suffix('\n')
        .expect("the Invite is one line, newline-terminated");
    assert!(invite.starts_with("shaman-v"), "{invite}");
    assert!(!invite.contains('\n'), "only the Invite: {invite}");
    assert!(!invite.contains('\u{1b}'), "no colour: {invite}");

    let laptop = TestServer::start("headless-laptop").await;
    laptop.log_in(&relay, "1", "octocat").await;
    wait_for_a_machine_waiting(&laptop, &address).await;
    let preview = laptop
        .client
        .preview_invite(invite)
        .await
        .expect("preview the Invite");
    assert_eq!(preview.ways, vec![Way::Relay(address.clone())]);
    let remote = laptop
        .client
        .redeem_invite(RedeemInviteRequest {
            invite: invite.into(),
            name: Some("headless".to_owned()),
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
        .expect("redeem the Invite through the Relay");
    assert_eq!(remote.name, "headless");

    assert!(
        !machine.logs().contains(invite),
        "an Invite reaches no Log (ADR-0008)"
    );
    laptop.shutdown().await;
}

/// This is what keeps these commands from the real home and the Server on this
/// machine: a command here has exactly what it was given, so a variable Shaman
/// comes to read cannot reach the real user's by being forgotten.
#[cfg(unix)]
#[tokio::test]
async fn a_machines_commands_carry_nothing_of_the_shell_that_ran_the_test() {
    let machine = Machine::new("isolation");
    let output = machine
        .isolated("/usr/bin/env")
        .output()
        .await
        .expect("run env");
    let printed = said(&output.stdout);
    let mut names = printed
        .lines()
        .filter_map(|line| line.split_once('=').map(|(name, _)| name))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.retain(|name| *name != "TMPDIR");
    assert_eq!(
        names,
        vec![
            "HOME",
            "NO_PROXY",
            "SHAMAN_CHANNEL",
            "SHAMAN_CLAUDE_PATH",
            "SHAMAN_CODEX_PATH",
            "SHAMAN_CONFIG_DIR",
            "SHAMAN_COPILOT_PATH",
            "SHAMAN_DATA_DIR",
            "SHAMAN_IDENTITY_STORE",
            "SHAMAN_STATE_DIR",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
        ],
        "{printed}"
    );
    let state_dir = machine.servers.state_dir().to_string_lossy().into_owned();
    for name in [
        "HOME",
        "SHAMAN_STATE_DIR",
        "SHAMAN_DATA_DIR",
        "SHAMAN_CONFIG_DIR",
    ] {
        assert!(
            printed.contains(&format!("{name}={state_dir}")),
            "{name} is this machine's: {printed}"
        );
    }
}

/// What `docs/relay/README.md` shows is what [`Machine`]s here are run through,
/// and how the commands exit is what it says.
#[test]
fn the_docs_show_the_commands_and_the_statuses_that_are_tested() {
    let docs = include_str!("../../../docs/relay/README.md");
    for line in [
        "shaman relay add https://relay.example.com",
        "shaman relay login https://relay.example.com",
        "#   Visit https://github.com/login/device and enter the code WDJB-MJHT",
        "shaman relay serve-through https://relay.example.com on",
        "INVITE=$(shaman serve invite --no-addresses)",
        "shaman serve peers [--json]",
        "shaman serve peers list [--json]",
        "shaman serve peers remove <peer>",
        "shaman serve peers remove --all --yes",
    ] {
        assert!(docs.lines().any(|shown| shown == line), "{line}");
    }
    // Each status means in the docs what it means in the help: both say one
    // list's words, whole, on a row of their own.
    for (status, meaning) in cli::EXIT_STATUSES {
        let row = format!("| {status} | {meaning} |");
        assert!(docs.lines().any(|shown| shown == row), "{row}");
    }
    assert_eq!(
        docs.lines()
            .skip_while(|line| *line != "#### Exit status")
            .take_while(|line| !line.starts_with("#### JSON"))
            .filter(|line| line.starts_with("| ") && !line.starts_with("| Status"))
            .filter(|line| !line.starts_with("| ---"))
            .count(),
        cli::EXIT_STATUSES.len(),
        "the docs' table holds these statuses alone"
    );
    assert!(docs.contains(cli::EXIT_BY_SIGNAL));
}

#[tokio::test]
async fn an_invite_comes_on_standard_output_with_json_and_never_reaches_the_log() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("invite-json");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;

    let plain = machine
        .succeed(&["serve", "invite", "--no-addresses"])
        .await;
    let plain_out = said(&plain.stdout);
    assert!(plain_out.starts_with("shaman-v2-"), "{plain_out}");
    assert_eq!(
        plain_out.lines().count(),
        1,
        "the invite alone: {plain_out:?}"
    );

    let issued = machine
        .succeed(&["serve", "invite", "--no-addresses", "--json"])
        .await;
    let invite: Value = serde_json::from_slice(&issued.stdout).expect("the Invite as JSON");
    let mut fields = invite.as_object().unwrap().keys().collect::<Vec<_>>();
    fields.sort();
    assert_eq!(
        fields,
        vec!["capabilities", "invite", "posture_ceiling", "ways"],
        "{invite}"
    );
    assert_eq!(ways_of(&invite), vec![format!("relay {address}")]);
    let invite_text = invite["invite"].as_str().expect("the invite string");
    assert!(invite_text.starts_with("shaman-v2-"), "{invite_text}");
    let logs = machine.logs();
    assert!(!logs.contains(invite_text));
}

/// CLI `--qr` was retired at cutover (ADR-0118); QR display belongs to `/serve` in the TUI.
#[tokio::test]
async fn the_retired_cli_qr_flag_is_rejected() {
    let machine = Machine::new("retired-qr");
    let refused = machine
        .run(&["serve", "invite", "--no-addresses", "--qr"])
        .await;
    assert!(
        !refused.status.success(),
        "--qr must be rejected after cutover"
    );
    assert_eq!(said(&refused.stdout), "");
}

#[tokio::test]
async fn the_listing_says_how_each_relay_stands_as_documented() {
    let mut relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("listing");

    let empty = machine.succeed(&["relay", "list"]).await;
    assert_eq!(said(&empty.stdout), "", "nothing to list");
    assert!(said(&empty.stderr).contains("holds no relay"));
    assert_eq!(
        machine.listing().await,
        json!({ "serving": false, "relays": [] })
    );

    machine.succeed(&["relay", "add", &address]).await;
    assert_eq!(
        machine.listing().await,
        json!({
            "serving": false,
            "relays": [{
                "address": address,
                "state": "login_needed",
                "account": null,
                "unreachable_reason": null,
                "serve_through": false,
                "login_under_way": false,
                "pinned_in": null,
            }],
        })
    );
    let shown = said(&machine.succeed(&["relay", "list"]).await.stdout);
    assert!(shown.contains(&address), "{shown}");
    assert!(shown.contains("Login needed"), "{shown}");

    // A login under way is said to be, and its code is left to `relay login`.
    let mut login = machine.begin_login(&address);
    let (_, code) = shown_login(&mut login).await;
    let listing = machine.listing().await;
    assert_eq!(listing["relays"][0]["login_under_way"], true);
    assert!(!listing.to_string().contains(&code), "{listing}");
    let shown = said(&machine.succeed(&["relay", "list"]).await.stdout);
    assert!(!shown.contains(&code), "{shown}");
    assert!(shown.contains("relay login"), "{shown}");
    relay.approve(&code, "1", "octocat");
    settled(login).await;

    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    assert_eq!(
        machine.listing().await["relays"][0],
        json!({
            "address": address,
            "state": "logged_in",
            "account": { "provider": "scripted", "username": "octocat" },
            "unreachable_reason": null,
            "serve_through": true,
            "login_under_way": false,
            "pinned_in": null,
        })
    );
    let shown = said(&machine.succeed(&["relay", "list"]).await.stdout);
    assert!(shown.contains("Logged in as octocat"), "{shown}");
    assert!(
        shown.contains("Serves through once serving is on"),
        "{shown}"
    );

    relay.stop().await;
    machine.wait_for_state(&address, "unreachable").await;
    let listing = machine.listing().await;
    assert!(
        listing["relays"][0]["unreachable_reason"].is_string(),
        "{listing}"
    );
    let shown = said(&machine.succeed(&["relay", "list"]).await.stdout);
    assert!(shown.contains("Unreachable"), "{shown}");

    // As in `/relay`, a login cannot help a Relay merely Unreachable: the Login
    // stands, and no login is begun.
    let standing = machine.succeed(&["relay", "login", &address]).await;
    assert_eq!(said(&standing.stdout), "", "there is nothing to visit");
    assert!(said(&standing.stderr).contains("Unreachable"));
}

#[tokio::test]
async fn a_relay_is_added_written_the_one_way_and_adding_it_again_is_success() {
    let machine = Machine::new("adding");

    let added = machine
        .succeed(&["relay", "add", "HTTPS://Relay.Example.COM:443/"])
        .await;
    assert_eq!(said(&added.stdout), "", "everything else is standard error");
    assert!(said(&added.stderr).contains("https://relay.example.com"));
    assert_eq!(
        machine.listing().await["relays"][0]["address"],
        "https://relay.example.com"
    );

    // Running a script twice is normal: what it asked for holds.
    let again = machine
        .succeed(&["relay", "add", "https://relay.example.com"])
        .await;
    assert!(said(&again.stderr).contains("already"), "{again:?}");
    assert_eq!(
        machine.listing().await["relays"].as_array().unwrap().len(),
        1
    );

    // An international name is held as it is dialled.
    machine.succeed(&["relay", "add", "bücher.example"]).await;
    assert_eq!(
        machine.listing().await["relays"][1]["address"],
        "https://xn--bcher-kva.example"
    );

    for bad in [
        "https://user:secret@relay.example.com",
        "ftp://relay.example.com",
        "not an address",
    ] {
        let refused = machine
            .exits(BAD_COMMAND_LINE, &["relay", "add", bad])
            .await;
        let told = said(&refused.stderr);
        assert!(told.contains("a relay's address is"), "{told}");
        assert!(!told.contains("secret"), "{told}");
    }
    let refused = machine
        .exits(
            BAD_COMMAND_LINE,
            &["relay", "add", "http://relay.example.com"],
        )
        .await;
    assert_eq!(
        said(&refused.stderr).trim(),
        "Error: non-loopback relay addresses must use https://"
    );
}

#[tokio::test]
async fn a_login_already_under_way_is_followed_and_a_standing_login_is_said_to_stand() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("followed-login");
    machine.succeed(&["relay", "add", &address]).await;

    let mut first = machine.begin_login(&address);
    let (uri, code) = shown_login(&mut first).await;

    // A second command follows that login rather than giving it up for another.
    let mut second = machine.begin_login(&address);
    let (uri_again, code_again) = shown_login(&mut second).await;
    assert_eq!(uri_again, uri);
    assert_eq!(code_again, code);

    relay.approve(&code, "1", "octocat");
    for login in [first, second] {
        let output = settled(login).await;
        assert_eq!(
            output.status.code(),
            Some(SUCCESS),
            "{}",
            said(&output.stderr)
        );
    }

    let standing = machine.succeed(&["relay", "login", &address]).await;
    assert_eq!(said(&standing.stdout), "", "there is nothing to visit");
    let told = said(&standing.stderr);
    assert!(told.contains("Logged in as octocat"), "{told}");
}

#[tokio::test]
async fn a_login_that_ends_otherwise_says_how_by_its_exit_status() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("refused-login");
    machine.succeed(&["relay", "add", &address]).await;

    let mut denied = machine.begin_login(&address);
    let (_, code) = shown_login(&mut denied).await;
    assert!(relay.provider.deny(&code));
    let output = settled(denied).await;
    assert_eq!(output.status.code(), Some(LOGIN_REFUSED));
    let told = said(&output.stderr);
    assert!(told.contains("The login at"), "{told}");

    // A refusal says what the Client's list would, the operator included.
    relay.provider.set_admitted("2", false);
    let mut unadmitted = machine.begin_login(&address);
    let (_, code) = shown_login(&mut unadmitted).await;
    relay.approve(&code, "2", "stranger");
    let output = settled(unadmitted).await;
    assert_eq!(output.status.code(), Some(LOGIN_REFUSED));
    let told = said(&output.stderr);
    assert!(told.contains("ask the relay's operator"), "{told}");
    let shown = said(&machine.succeed(&["relay", "list"]).await.stdout);
    assert!(shown.contains("ask the relay's operator"), "{shown}");

    let unknown = machine
        .exits(FAILED, &["relay", "login", "https://elsewhere.example"])
        .await;
    assert!(
        said(&unknown.stderr).contains("relay add"),
        "{}",
        said(&unknown.stderr)
    );
}

#[tokio::test]
async fn a_login_nobody_finishes_lapses_by_its_own_exit_status() {
    let relay =
        TestRelay::with_provider(ScriptedProvider::new().with_expiry(Duration::from_millis(50)))
            .await;
    let address = relay.address();
    let machine = Machine::new("lapsed-login");
    machine.succeed(&["relay", "add", &address]).await;

    let output = timeout(
        PROGRESS_DEADLINE * 2,
        machine.shaman(&["relay", "login", &address]).output(),
    )
    .await
    .expect("a login that expires ends")
    .expect("run shaman relay login");
    assert_eq!(
        output.status.code(),
        Some(LOGIN_LAPSED),
        "{}",
        said(&output.stderr)
    );
}

#[tokio::test]
async fn a_relay_that_cannot_be_reached_fails_a_login_as_a_failure() {
    let mut relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("unreachable-login");
    machine.succeed(&["relay", "add", &address]).await;
    relay.stop().await;

    let refused = machine.exits(FAILED, &["relay", "login", &address]).await;
    assert_eq!(said(&refused.stdout), "", "no login began");
    assert!(
        said(&refused.stderr).contains("Could not begin a login"),
        "{}",
        said(&refused.stderr)
    );
}

/// A login is the Server's, so its command ending takes nothing from it: the
/// next command finds the same code, as a Client would (ADR-0048).
#[tokio::test]
async fn killing_the_command_leaves_the_login_under_way_where_a_client_finds_it() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("killed-login");
    machine.succeed(&["relay", "add", &address]).await;

    let mut login = machine.begin_login(&address);
    let (_, code) = shown_login(&mut login).await;
    login.kill().await.expect("kill the command");
    login.wait().await.expect("the command ends");

    let mut found = machine.begin_login(&address);
    let (_, found_code) = shown_login(&mut found).await;
    assert_eq!(found_code, code, "the same login, still under way");

    // A Client attached to the same Server finds it, by the Server's own list.
    let client = shaman::managed_client::ManagedClient::connect(
        machine
            .servers
            .client_config(machine.channel)
            .with_identity_store(shaman::IdentityStoreChoice::File),
    )
    .await
    .expect("attach a Client");
    let listing = client.list_relays().await.expect("list the Relays");
    let under_way = listing.relays[0].login.as_ref().expect("a login under way");
    assert!(under_way.instructions.is_none());
    assert_eq!(under_way.outcome, RelayLoginOutcome::Pending);

    relay.approve(&code, "1", "octocat");
    assert_eq!(settled(found).await.status.code(), Some(SUCCESS));
}

#[cfg(unix)]
#[tokio::test]
async fn interrupting_the_command_says_the_login_goes_on_and_exits_as_interrupted() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("interrupted-login");
    machine.succeed(&["relay", "add", &address]).await;

    let mut login = machine.begin_login(&address);
    let (_, code) = shown_login(&mut login).await;
    let pid = i32::try_from(login.id().expect("the command runs")).unwrap();
    // SAFETY: `kill` is given the pid of a child this test has not yet waited on.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGINT) }, 0);
    let output = settled(login).await;
    assert_eq!(
        output.status.code(),
        Some(INTERRUPTED),
        "{}",
        said(&output.stderr)
    );
    let told = said(&output.stderr);
    assert!(told.contains("under way"), "{told}");
    assert!(told.contains("relay login"), "{told}");

    let mut found = machine.begin_login(&address);
    assert_eq!(shown_login(&mut found).await.1, code);
    relay.approve(&code, "1", "octocat");
    assert_eq!(settled(found).await.status.code(), Some(SUCCESS));
}

/// `shaman relay login | head -1`: whatever reads the line goes, and the command
/// follows the login to its end all the same. The address and the code share
/// that one line, so whoever read it has both.
#[tokio::test]
async fn a_reader_that_goes_after_the_line_costs_the_login_nothing() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("closed-after-line");
    machine.succeed(&["relay", "add", &address]).await;

    let mut login = machine.begin_login(&address);
    let (_, code) = shown_login(&mut login).await;
    drop(login.stdout.take());
    relay.approve(&code, "1", "octocat");
    let output = settled(login).await;
    assert_eq!(
        output.status.code(),
        Some(SUCCESS),
        "{}",
        said(&output.stderr)
    );
    assert!(!said(&output.stderr).contains("panicked"));
}

/// A standard output closed before the line is written: the code still reaches
/// whoever is running this, on standard error, and the login is still followed.
#[tokio::test]
async fn a_standard_output_closed_before_the_line_leaves_it_on_standard_error() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("closed-before-line");
    machine.succeed(&["relay", "add", &address]).await;

    let mut login = machine.begin_login(&address);
    drop::<Option<ChildStdout>>(login.stdout.take());
    let stderr = login.stderr.take().expect("standard error is piped");
    let mut lines = BufReader::new(stderr).lines();
    let code = timeout(PROGRESS_DEADLINE * 2, async {
        loop {
            let line = lines
                .next_line()
                .await
                .expect("read standard error")
                .expect("the command says where to go before it ends");
            if line.starts_with("Visit ") {
                break parsed_login(&line).1;
            }
        }
    })
    .await
    .expect("the line comes");
    relay.approve(&code, "1", "octocat");
    let status = timeout(PROGRESS_DEADLINE * 2, login.wait())
        .await
        .expect("the command ends with the login")
        .expect("wait for shaman relay login");
    assert_eq!(status.code(), Some(SUCCESS));
}

/// A Server stopped by its user takes the login with it, and the command leaves
/// as a Client does, starting no other in its place.
#[tokio::test]
async fn a_server_stopped_mid_follow_ends_the_command_as_a_failure() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("stopped-mid-follow");
    machine.succeed(&["relay", "add", &address]).await;

    let mut login = machine.begin_login(&address);
    shown_login(&mut login).await;
    machine.succeed(&["server", "stop"]).await;
    let output = settled(login).await;
    assert_eq!(
        output.status.code(),
        Some(FAILED),
        "{}",
        said(&output.stderr)
    );
    let told = said(&output.stderr);
    assert!(told.contains("Stopped following the login"), "{told}");
    assert_eq!(
        machine.servers.servers_running(),
        0,
        "none starts in its place"
    );
}

#[tokio::test]
async fn serve_through_says_what_it_does_and_may_be_run_twice() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("serve-through");
    machine.succeed(&["relay", "add", &address]).await;

    // As in `/relay`, the choice is remembered ahead of the login it waits on.
    let on = machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    assert_eq!(said(&on.stdout), "");
    let told = said(&on.stderr);
    assert!(told.contains("once it is logged in there"), "{told}");
    assert!(told.contains("reachable through this relay"), "{told}");
    assert_eq!(machine.listing().await["relays"][0]["serve_through"], true);

    let twice = machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    assert_eq!(machine.listing().await["relays"][0]["serve_through"], true);
    assert!(said(&twice.stderr).contains("reachable through this relay"));

    let off = machine
        .succeed(&["relay", "serve-through", &address, "off"])
        .await;
    let told = said(&off.stderr);
    assert!(told.contains("no longer serves through"), "{told}");
    assert!(told.contains("login"), "says what stays: {told}");
    assert_eq!(machine.listing().await["relays"][0]["serve_through"], false);

    machine
        .exits(
            BAD_COMMAND_LINE,
            &["relay", "serve-through", &address, "maybe"],
        )
        .await;
    let unknown = machine
        .exits(
            FAILED,
            &["relay", "serve-through", "https://elsewhere.example", "on"],
        )
        .await;
    assert!(said(&unknown.stderr).contains("relay add"));
}

#[tokio::test]
async fn removing_a_relay_says_what_became_of_the_login_at_it() {
    let mut relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("removal");
    machine.log_in(&relay, &address).await;

    let removed = machine.succeed(&["relay", "remove", &address]).await;
    assert_eq!(said(&removed.stdout), "");
    let told = said(&removed.stderr);
    assert!(told.contains(&format!("Removed {address}")), "{told}");
    assert_eq!(
        machine.listing().await["relays"],
        json!([]),
        "gone from here"
    );

    // Removing what is not held is told: a mistyped address would otherwise
    // leave the machine logged in where the script took it to have left.
    machine.exits(FAILED, &["relay", "remove", &address]).await;

    machine.log_in(&relay, &address).await;
    relay.stop().await;
    let unconfirmed = machine
        .exits(REMOVAL_UNCONFIRMED, &["relay", "remove", &address])
        .await;
    let told = said(&unconfirmed.stderr);
    assert!(told.contains("the relay did not answer"), "{told}");
    assert_eq!(machine.listing().await["relays"], json!([]));
}

/// A Relay never logged in at holds nothing of this Server, so removing one whose
/// address is dead leaves nothing for its operator: it is no case for status 3,
/// and nothing is dialled for it.
#[tokio::test]
async fn removing_a_relay_never_logged_in_at_asks_nothing_of_it() {
    let machine = Machine::new("removal-never-logged-in");
    // Port 9 answers nothing, and a route that counted a dial would say the same.
    machine
        .succeed(&["relay", "add", "http://127.0.0.1:9"])
        .await;
    let removed = machine
        .succeed(&["relay", "remove", "http://127.0.0.1:9"])
        .await;
    let told = said(&removed.stderr);
    assert!(told.contains("held no login"), "{told}");
    assert!(!told.contains("did not answer"), "{told}");
    assert_eq!(machine.listing().await["relays"], json!([]));
}

/// One an earlier Shaman stored at a plain `http://` address elsewhere than this
/// machine is Served through by nobody and asked nothing, so removing it leaves
/// nothing to try again: it succeeds, saying its Relay was not told (ADR-0105).
#[tokio::test]
async fn removing_a_relay_at_an_address_no_longer_used_succeeds_saying_it_was_not_told() {
    const PLAIN: &str = "http://relay.example.test";
    let machine = Machine::new("removal-plain-http");
    let channel = machine.servers.state_dir().join(machine.channel);
    std::fs::create_dir_all(&channel).expect("make the data directory");
    std::fs::write(
        channel.join("relays.json"),
        json!([{
            "address": PLAIN,
            "logged_in": true,
            "login_needed": false,
            "serve_through": true,
        }])
        .to_string(),
    )
    .expect("store what an earlier Shaman would have");

    let listing = machine.listing().await;
    let kept = &listing["relays"][0];
    assert_eq!(
        (&kept["address"], &kept["state"], &kept["serve_through"]),
        (&json!(PLAIN), &json!("unreachable"), &json!(false)),
        "{listing}"
    );

    let removed = machine.succeed(&["relay", "remove", PLAIN]).await;
    let told = said(&removed.stderr);
    assert!(
        told.contains(&format!(
            "Removed {PLAIN}; the relay was not told, because its address is no longer used"
        )),
        "{told}"
    );
    assert!(!told.contains("did not answer"), "{told}");
    assert_eq!(machine.listing().await["relays"], json!([]));
}

/// A Login the Relay came to refuse may still stand there, one fresh login from
/// any Server of its Account restoring it, so that is asked of it all the same.
#[tokio::test]
async fn removing_a_relay_whose_login_lapsed_still_asks_it_to_forget() {
    let mut relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("removal-lapsed");
    machine.log_in(&relay, &address).await;
    relay.provider.set_admitted("1", false);
    machine.wait_for_state(&address, "login_needed").await;

    let removed = machine.succeed(&["relay", "remove", &address]).await;
    assert!(
        said(&removed.stderr).contains("forgot this server's login"),
        "{}",
        said(&removed.stderr)
    );
    assert!(relay.running().store().logins().await.unwrap().is_empty());

    // The same lapsed Login at a Relay that does not answer may be left there.
    relay.provider.set_admitted("1", true);
    machine.log_in(&relay, &address).await;
    relay.provider.set_admitted("1", false);
    machine.wait_for_state(&address, "login_needed").await;
    relay.stop().await;
    machine
        .exits(REMOVAL_UNCONFIRMED, &["relay", "remove", &address])
        .await;
}

/// A login given up as its Relay is removed may have formed a Login there at the
/// last moment, so the Relay is asked to forget, though none was ever recorded.
#[tokio::test]
async fn removing_a_relay_with_a_login_under_way_still_asks_it_to_forget() {
    let mut relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("removal-under-way");
    machine.succeed(&["relay", "add", &address]).await;
    let mut login = machine.begin_login(&address);
    shown_login(&mut login).await;
    relay.route.set_online(false).await;
    machine
        .exits(REMOVAL_UNCONFIRMED, &["relay", "remove", &address])
        .await;
    drop(login);
    relay.stop().await;
}

/// A pipe closed by its reader takes no Invite, which goes nowhere else and fails.
#[tokio::test]
async fn an_invite_no_reader_takes_is_a_failure_and_goes_nowhere_else() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("invite-unread");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;

    let mut issuing = machine
        .shaman(&["serve", "invite", "--no-addresses"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run shaman serve invite");
    drop(issuing.stdout.take());
    let output = settled(issuing).await;
    assert_eq!(output.status.code(), Some(FAILED));
    let told = said(&output.stderr);
    assert!(told.contains("could not print the invite"), "{told}");
    assert!(!told.contains("shaman-v"), "{told}");
}

#[tokio::test]
async fn a_pinned_relay_is_listed_as_pinned_and_refuses_its_removal() {
    let machine = Machine::new("pinned");
    machine.pin(json!({
        "serving": {
            "port": 0,
            "bindAddress": "127.0.0.1",
            "relays": ["https://pinned.example.com"],
        },
    }));

    let listing = machine.listing().await;
    let pinned_in = listing["relays"][0]["pinned_in"]
        .as_str()
        .expect("the document is named")
        .to_owned();
    assert!(pinned_in.ends_with("shaman.jsonc"), "{pinned_in}");
    let shown = said(&machine.succeed(&["relay", "list"]).await.stdout);
    assert!(shown.contains(&pinned_in), "{shown}");

    // What a script asked for holds: the Relay is there.
    machine
        .succeed(&["relay", "add", "https://pinned.example.com"])
        .await;
    let refused = machine
        .exits(FAILED, &["relay", "remove", "https://pinned.example.com"])
        .await;
    let told = said(&refused.stderr);
    assert!(told.contains("is pinned by serving.relays"), "{told}");
    assert!(told.contains("take it out there"), "{told}");
    assert!(
        !told.contains(" in /settings,"),
        "a screenless machine has no /settings to be sent to first: {told}"
    );
    assert!(told.contains(&pinned_in), "{told}");
}

#[tokio::test]
async fn an_invite_offers_every_way_unless_told_otherwise() {
    let relay = TestRelay::start().await;
    let other = TestRelay::start().await;
    let (address, other_address) = (relay.address(), other.address());
    let machine = Machine::new("every-way");
    // Every interface, unlike the rest here: only a listener another machine
    // could reach has addresses to offer, which is what this looks at. Nothing
    // connects to it, and a listener admits only pinned Peers.
    machine.pin(json!({ "serving": { "port": 0 } }));
    machine.log_in(&relay, &address).await;
    machine.log_in(&other, &other_address).await;
    for served in [&address, &other_address] {
        machine
            .succeed(&["relay", "serve-through", served, "on"])
            .await;
    }

    let every = machine.succeed(&["serve", "invite", "--json"]).await;
    let every: Value = serde_json::from_slice(&every.stdout).unwrap();
    let ways = ways_of(&every);
    assert!(ways.contains(&format!("relay {address}")), "{ways:?}");
    assert!(ways.contains(&format!("relay {other_address}")), "{ways:?}");
    let direct = ways
        .iter()
        .filter_map(|way| way.strip_prefix("direct "))
        .map(|way| way.parse::<std::net::SocketAddr>().unwrap())
        .collect::<Vec<_>>();
    assert!(
        direct
            .iter()
            .all(|way| !way.ip().is_loopback() && way.port() != 0),
        "an address another machine could reach, at the port listened on: {direct:?}"
    );

    let no_addresses = machine
        .succeed(&["serve", "invite", "--no-addresses", "--json"])
        .await;
    let no_addresses: Value = serde_json::from_slice(&no_addresses.stdout).unwrap();
    assert_eq!(
        ways_of(&no_addresses),
        vec![format!("relay {address}"), format!("relay {other_address}")]
    );

    // Exactly the Relay asked for, however it is written.
    let written_otherwise = address.replace("http://", "HTTP://") + "/";
    let only = machine
        .succeed(&[
            "serve",
            "invite",
            "--no-addresses",
            "--relay",
            &written_otherwise,
            "--json",
        ])
        .await;
    let only: Value = serde_json::from_slice(&only.stdout).unwrap();
    assert_eq!(ways_of(&only), vec![format!("relay {address}")]);

    let no_relays = machine
        .run(&["serve", "invite", "--no-relays", "--json"])
        .await;
    if direct.is_empty() {
        assert_eq!(no_relays.status.code(), Some(FAILED));
    } else {
        let no_relays: Value = serde_json::from_slice(&no_relays.stdout).unwrap();
        assert!(
            ways_of(&no_relays)
                .iter()
                .all(|way| way.starts_with("direct ")),
            "{no_relays}"
        );
        assert!(
            no_relays.get("short_code").is_none(),
            "short_code retired at cutover: {no_relays}"
        );
    }
}

#[tokio::test]
async fn an_invite_issued_again_replaces_the_one_before_it() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("issued-again");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;

    let first = said(&machine.succeed(&["serve", "invite"]).await.stdout);
    let second = said(&machine.succeed(&["serve", "invite"]).await.stdout);
    assert_ne!(first, second);

    let laptop = TestServer::start("issued-again-laptop").await;
    laptop.log_in(&relay, "1", "octocat").await;
    wait_for_a_machine_waiting(&laptop, &address).await;
    let refused = laptop
        .client
        .redeem_invite(RedeemInviteRequest {
            invite: first.trim().into(),
            name: Some("first".to_owned()),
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
        .expect_err("the earlier Invite is replaced");
    assert_eq!(
        super::error_code(&refused),
        shaman::protocol::SessionErrorCode::InviteSuperseded
    );
    laptop.shutdown().await;
}

#[tokio::test]
async fn asking_for_a_relay_the_server_cannot_offer_fails_naming_why_and_opens_nothing() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("cannot-offer");

    let not_held = machine
        .exits(FAILED, &["serve", "invite", "--relay", &address])
        .await;
    assert_eq!(said(&not_held.stdout), "", "no Invite");
    let told = said(&not_held.stderr);
    assert!(told.contains("holds no relay at"), "{told}");
    assert!(told.contains("relay add"), "{told}");

    machine.succeed(&["relay", "add", &address]).await;
    let login_needed = machine
        .exits(FAILED, &["serve", "invite", "--relay", &address])
        .await;
    let told = said(&login_needed.stderr);
    assert!(told.contains("Login needed"), "{told}");
    assert!(told.contains("relay login"), "{told}");

    machine.log_in(&relay, &address).await;
    let not_served_through = machine
        .exits(FAILED, &["serve", "invite", "--relay", &address])
        .await;
    let told = said(&not_served_through.stderr);
    assert!(told.contains("does not serve through"), "{told}");
    assert!(told.contains("relay serve-through"), "{told}");

    let bad = machine
        .exits(
            BAD_COMMAND_LINE,
            &[
                "serve",
                "invite",
                "--relay",
                "https://user:secret@a.example",
            ],
        )
        .await;
    assert!(
        !said(&bad.stderr).contains("secret"),
        "{}",
        said(&bad.stderr)
    );

    // `--no-addresses` with no Relay it can offer has nothing to offer either.
    let nothing = machine
        .exits(FAILED, &["serve", "invite", "--no-addresses"])
        .await;
    assert!(said(&nothing.stderr).contains("no way to offer"));

    assert_eq!(
        machine.listing().await["serving"],
        false,
        "a refusal that could be told beforehand turns nothing on"
    );
}

/// That a listener can reach nobody else can be told from the Settings alone, so
/// asking for it opens nothing: no listener, and nothing written to the document.
#[tokio::test]
async fn a_listener_only_this_machine_can_reach_is_not_offered_and_opens_nothing() {
    let machine = Machine::new("loopback-listener");
    machine.succeed(&["relay", "list"]).await;
    let before = std::fs::read_to_string(machine.document()).unwrap();

    let refused = machine
        .exits(FAILED, &["serve", "invite", "--no-relays"])
        .await;
    assert_eq!(said(&refused.stdout), "");
    let told = said(&refused.stderr);
    assert!(told.contains("no way to offer"), "{told}");
    assert!(
        told.contains("127.0.0.1"),
        "names what it listens at: {told}"
    );
    assert!(!told.contains("Serving is now on"), "{told}");
    assert_eq!(machine.listing().await["serving"], false);
    assert_eq!(
        std::fs::read_to_string(machine.document()).unwrap(),
        before,
        "what cannot be offered changes no Setting"
    );

    // Offered nothing else either, asked for every way.
    let every = machine.exits(FAILED, &["serve", "invite"]).await;
    assert!(said(&every.stderr).contains("relay add"));
    assert_eq!(machine.listing().await["serving"], false);
}

/// So too of a listener its Settings turn off.
#[tokio::test]
async fn a_listener_turned_off_is_not_offered_and_opens_nothing() {
    let machine = Machine::new("listener-off");
    machine.pin(json!({ "serving": { "listener": false, "port": 0 } }));
    let refused = machine
        .exits(FAILED, &["serve", "invite", "--no-relays"])
        .await;
    assert!(said(&refused.stderr).contains("serving.listener"));
    assert_eq!(machine.listing().await["serving"], false);
}

/// Only trying can tell that a port is taken, so this one does turn Serving on,
/// and says so. It binds every interface, unlike the rest here, since a loopback
/// listener is refused beforehand; nothing connects, and a listener admits only
/// pinned Peers.
#[tokio::test]
async fn a_listener_that_cannot_listen_is_said_where_nothing_else_is_offered() {
    let machine = Machine::new("failed-listener-alone");
    let taken = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    machine.pin(json!({ "serving": { "port": port, "bindAddress": "0.0.0.0" } }));

    let refused = machine
        .exits(FAILED, &["serve", "invite", "--no-relays"])
        .await;
    assert_eq!(said(&refused.stdout), "");
    let told = said(&refused.stderr);
    assert!(told.contains("no way to offer"), "{told}");
    // A machine with no address another could reach is told so beforehand.
    if !told.contains("no address another machine could reach") {
        assert!(told.contains("not listening"), "{told}");
        assert!(told.contains("Serving is now on"), "{told}");
    }
}

#[tokio::test]
async fn a_listener_that_cannot_listen_is_said_and_a_relay_is_offered_all_the_same() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("failed-listener");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    let taken = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    machine.pin(json!({ "serving": { "port": port, "bindAddress": "127.0.0.1" } }));
    machine.succeed(&["server", "stop"]).await;

    let issued = machine.succeed(&["serve", "invite", "--json"]).await;
    let told = said(&issued.stderr);
    assert!(told.contains("not listening"), "{told}");
    let issued: Value = serde_json::from_slice(&issued.stdout).unwrap();
    assert_eq!(ways_of(&issued), vec![format!("relay {address}")]);
    assert!(
        !told.contains("listening again"),
        "tried again, and it still is not: {told}"
    );

    // Tried again where it now can, it says so.
    drop(taken);
    let recovered = machine
        .succeed(&["serve", "invite", "--relay", &address])
        .await;
    let told = said(&recovered.stderr);
    assert!(told.contains("listening again"), "{told}");
    assert!(!told.contains("Serving is now on"), "it was on: {told}");
}

/// ADR-0067: a document may say Serving is on while it is not in force. Serving
/// is off, so it is turned on; what the document said on its own does nothing.
#[tokio::test]
async fn an_outside_edit_turning_serving_on_is_not_taken_for_serving_being_on() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let machine = Machine::new("outside-edit");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    machine.pin(json!({
        "serving": { "enabled": true, "port": 0, "bindAddress": "127.0.0.1" },
    }));
    assert_eq!(machine.listing().await["serving"], false);

    let issued = machine
        .succeed(&["serve", "invite", "--no-addresses"])
        .await;
    assert!(said(&issued.stderr).contains("Serving is now on"));
    assert_eq!(machine.listing().await["serving"], true);
}

/// ADR-0050: a key the Server cannot read is never made anew, and Serving fails
/// where its user can see, as `/serve` does: by the Server's own words.
#[tokio::test]
async fn an_identity_key_that_cannot_be_read_fails_as_it_does_everywhere() {
    let machine = Machine::new("unreadable-key");
    // A Server started Serving makes the key.
    machine.pin(json!({
        "serving": { "enabled": true, "port": 0, "bindAddress": "127.0.0.1" },
    }));
    machine.succeed(&["relay", "list"]).await;
    machine.succeed(&["server", "stop"]).await;

    let data_dir = machine.servers.state_dir().join(machine.channel);
    let seed_path = crate::support::serving_connection::identity_seed_path_in(&data_dir);
    std::fs::remove_file(&seed_path).expect("take the key away from under its marker");
    assert!(data_dir.join("server-identity.json").exists());

    // Listening where another machine could, so nothing refuses it beforehand.
    machine.pin(json!({ "serving": { "enabled": true, "port": 0 } }));
    let refused = machine.exits(FAILED, &["serve", "invite"]).await;
    assert_eq!(said(&refused.stdout), "");
    let told = said(&refused.stderr);
    assert!(told.contains("identity seed file"), "{told}");
    assert!(!told.contains("Serving is now on"), "{told}");

    // With Serving off to begin with, what is asked for is not taken for done.
    machine.succeed(&["server", "stop"]).await;
    machine.pin(json!({ "serving": { "enabled": false, "port": 0 } }));
    let refused = machine.exits(FAILED, &["serve", "invite"]).await;
    assert_eq!(said(&refused.stdout), "");
    let told = said(&refused.stderr);
    assert!(told.contains("identity seed file"), "{told}");
    assert!(told.contains("could not start"), "{told}");
    assert!(!told.contains("Serving is now on"), "{told}");

    let shown = said(&machine.succeed(&["relay", "list"]).await.stderr);
    assert!(
        !shown.contains("identity key"),
        "reading it needs no key: {shown}"
    );
    assert!(!seed_path.exists(), "no key is made in its place");
}

#[tokio::test]
async fn each_command_starts_a_server_as_a_client_would_and_says_so_on_standard_error() {
    let machine = Machine::new("starting");

    let started = machine.succeed(&["relay", "list", "--json"]).await;
    let told = said(&started.stderr);
    assert!(told.contains("Started a Shaman server"), "{told}");
    assert!(
        serde_json::from_slice::<Value>(&started.stdout).is_ok(),
        "standard output is the listing alone"
    );

    let attached = machine.succeed(&["relay", "list"]).await;
    assert!(!said(&attached.stderr).contains("Started"));

    // A stop holds a Keeper back, and no Client: one starts a Server again.
    machine.succeed(&["server", "stop"]).await;
    let after_stop = machine.succeed(&["relay", "list"]).await;
    assert!(said(&after_stop.stderr).contains("Started a Shaman server"));
}

#[tokio::test]
async fn a_command_line_that_cannot_be_read_exits_as_one_and_help_hides_nothing_it_should_not() {
    let machine = Machine::new("command-line");
    for bad in [
        &["relay"][..],
        &["serve"],
        &["relay", "frobnicate"],
        &["relay", "add"],
        &["relay", "serve-through", "https://relay.example.com"],
        &[
            "serve",
            "invite",
            "--no-relays",
            "--relay",
            "https://a.example",
        ],
        &["serve", "invite", "--no-addresses", "--no-relays"],
        &["serve", "invite", "--nonsense"],
    ] {
        machine.exits(BAD_COMMAND_LINE, bad).await;
    }
    let nothing = machine
        .exits(
            BAD_COMMAND_LINE,
            &["serve", "invite", "--no-addresses", "--no-relays"],
        )
        .await;
    assert!(
        said(&nothing.stderr).contains("no way to offer"),
        "{}",
        said(&nothing.stderr)
    );
    assert_eq!(
        machine.servers.servers_running(),
        0,
        "none of those needed a Server"
    );

    for command in [
        &["--help"][..],
        &["relay", "--help"],
        &["serve", "--help"],
        &["serve", "invite", "--help"],
        &["relay", "login", "--help"],
    ] {
        let help = said(&machine.succeed(command).await.stdout);
        assert!(!help.contains("-ms"), "no test's flag: {help}");
        assert!(!help.contains("__server"), "{help}");
    }
    let top = said(&machine.succeed(&["--help"]).await.stdout);
    assert!(top.contains("relay") && top.contains("serve"), "{top}");
    let relay_help = said(&machine.succeed(&["relay", "--help"]).await.stdout);
    assert!(relay_help.contains("Exit status"), "{relay_help}");
    let serve_help = said(&machine.succeed(&["serve", "invite", "--help"]).await.stdout);
    assert!(serve_help.contains("Exit status"), "{serve_help}");
}

/// What `/serve` asks of the Server as it opens, which the command line shares:
/// Serving turned on where it was off and left alone where it is on, and only the
/// addresses another machine could reach.
#[tokio::test]
async fn the_server_decides_what_preparing_to_issue_an_invite_turns_on_and_lists() {
    let server = TestServer::start("preparation").await;
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(std::net::Ipv4Addr::LOCALHOST.into()),
        },
    ] {
        server.client.mutate_setting(mutation).await.unwrap();
    }

    let first = server.client.prepare_serving().await.unwrap();
    assert_eq!(first.change, Some(ServingChange::TurnedOn));
    assert!(
        first
            .settings
            .expect("the Setting changed")
            .settings
            .serving
            .enabled
    );
    assert_eq!(
        first.addresses,
        Vec::new(),
        "loopback reaches this machine alone"
    );

    let again = server.client.prepare_serving().await.unwrap();
    assert_eq!(again.change, None);
    assert_eq!(again.settings, None, "nothing changed");
    assert!(server.client.serving_standing().await.unwrap().enabled);
    server.shutdown().await;
}

/// Preparing to issue an Invite where Serving cannot start for want of the
/// identity key says why in kind, as `/serve` needs to offer what puts it
/// right: here a key lost for good, with what starting again would end.
#[tokio::test]
async fn preparing_serving_without_its_identity_key_says_why_in_kind() {
    let server = TestServer::start("preparation-refused").await;
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(std::net::Ipv4Addr::LOCALHOST.into()),
        },
    ] {
        server.client.mutate_setting(mutation).await.unwrap();
    }
    // A marker naming another platform's hardware, as a data directory
    // copied from another machine has.
    let foreign = if cfg!(windows) {
        "macos_secure_enclave"
    } else {
        "windows_tpm"
    };
    std::fs::write(
        server
            .state
            .path()
            .join(&server.channel)
            .join("server-identity.json"),
        json!({
            "kept_in": foreign,
            "item": "6f9619ff-8b86-d011-b42d-00c04fc964ff",
            "fingerprint": "copied",
        })
        .to_string(),
    )
    .unwrap();

    let refused = server.client.prepare_serving().await.unwrap_err();
    let refusal = refused
        .downcast_ref::<SessionError>()
        .expect("the Server refuses in its own words");
    assert_eq!(refusal.code, SessionErrorCode::ServingListenerFailed);
    let problem = refusal
        .identity_problem
        .as_deref()
        .expect("the refusal says why in kind");
    assert_eq!(
        problem.disposition,
        IdentityProblemDisposition::ConfirmedPermanentLoss
    );
    assert_eq!(
        problem.blast_radius,
        Some(IdentityBlastRadius::default()),
        "its own Client is told what a new identity would end"
    );
    server.shutdown().await;
}

/// The Server says why typed, for each Client to word what to do about it: the
/// Server's answer has no Client's commands in it, and a Relay's standing is its
/// row's.
#[tokio::test]
async fn the_server_says_why_an_invite_cannot_be_issued_in_no_clients_words() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let server = TestServer::start("typed-refusals").await;
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(std::net::Ipv4Addr::LOCALHOST.into()),
        },
    ] {
        server.client.mutate_setting(mutation).await.unwrap();
    }
    let offer = |addresses, relays| OfferInviteRequest {
        addresses,
        hostnames: Vec::new(),
        manual_addresses: Vec::new(),
        relays,
        wsl: None,
        grant: Default::default(),
    };

    let nothing = server
        .client
        .offer_invite(offer(true, InviteRelays::Every))
        .await
        .unwrap();
    let InviteOfferAnswer::NothingToOffer { why, .. } = &nothing else {
        panic!("{nothing:?}");
    };
    assert_eq!(
        why,
        &vec![
            WayLeftOut::ListenerLoopback {
                at: std::net::Ipv4Addr::LOCALHOST.into()
            },
            WayLeftOut::NoRelayHeld,
        ]
    );
    assert!(!format!("{nothing:?}").contains("shaman "), "{nothing:?}");

    let not_held = server
        .client
        .offer_invite(offer(true, InviteRelays::Only(vec![address.clone()])))
        .await
        .unwrap();
    assert_eq!(
        not_held,
        InviteOfferAnswer::RelayWithheld {
            why: vec![WayLeftOut::NoRelayAt {
                address: address.clone(),
                held: Vec::new(),
            }],
        }
    );

    server.client.add_relay(address.clone()).await.unwrap();
    let login_needed = server
        .client
        .offer_invite(offer(false, InviteRelays::Every))
        .await
        .unwrap();
    let InviteOfferAnswer::NothingToOffer { serving, why } = login_needed else {
        panic!("{login_needed:?}");
    };
    assert_eq!(serving, None, "told beforehand, so nothing was turned on");
    assert!(
        matches!(&why[..], [WayLeftOut::RelayLoginNeeded { relay }] if relay.address == address)
    );

    server.log_in(&relay, "1", "octocat").await;
    let not_served_through = server
        .client
        .offer_invite(offer(false, InviteRelays::Only(vec![address.clone()])))
        .await
        .unwrap();
    assert_eq!(
        not_served_through,
        InviteOfferAnswer::RelayWithheld {
            why: vec![WayLeftOut::RelayNotServedThrough {
                address: address.clone()
            }],
        }
    );

    server
        .client
        .set_relay_serve_through(&address, true)
        .await
        .unwrap();
    let issued = server
        .client
        .offer_invite(offer(true, InviteRelays::Every))
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(issued) = issued else {
        panic!("{issued:?}");
    };
    assert_eq!(issued.serving, Some(ServingChange::TurnedOn));
    assert_eq!(issued.issued.ways, vec![Way::Relay(address.clone())]);
    assert_eq!(
        issued.left_out,
        vec![WayLeftOut::ListenerLoopback {
            at: std::net::Ipv4Addr::LOCALHOST.into()
        }]
    );
    server.shutdown().await;
}

/// Two Clients asking at once share one login, whichever gets there first, and
/// no asking ever ends one under way: ADR-0048 has it that a login is the
/// Server's, so a Client's code never dies by another's opening `/relay`.
#[tokio::test]
async fn clients_asking_for_a_login_at_once_share_it_and_only_afresh_replaces_a_login() {
    let relay = TestRelay::start().await;
    let address = relay.address();
    let server = TestServer::start("login-lead").await;
    server.client.add_relay(address.clone()).await.unwrap();

    let (first, second) = tokio::join!(
        server.client.log_in_at_relay(&address, false),
        server.client.log_in_at_relay(&address, false),
    );
    let login_of = |lead: RelayLoginLead| match lead.standing {
        RelayLoginStanding::Begun { login } => (true, login),
        RelayLoginStanding::UnderWay { login } => (false, login),
        RelayLoginStanding::Standing { relay } => panic!("no Login stands yet: {relay:?}"),
    };
    let (first, second) = (login_of(first.unwrap()), login_of(second.unwrap()));
    assert_eq!(first.1, second.1, "one login");
    assert_ne!(first.0, second.0, "begun once");

    // Nor does asking afresh end one under way.
    let afresh = server.client.log_in_at_relay(&address, true).await.unwrap();
    assert_eq!(login_of(afresh), (false, first.1.clone()));

    relay.approve(&first.1.instructions.unwrap().user_code, "1", "octocat");
    let ended = server.client.follow_relay_login(&address).await.unwrap();
    assert!(ended.instructions.is_none());
    assert!(matches!(ended.outcome, RelayLoginOutcome::Done { .. }));

    let standing = server
        .client
        .log_in_at_relay(&address, false)
        .await
        .unwrap();
    let RelayLoginStanding::Standing { relay: stands } = standing.standing else {
        panic!("a Login stands, and none is begun: {standing:?}");
    };
    assert_eq!(stands.account.unwrap().username, "octocat");

    // To stand under another Account a reader asks for one where a Login stands.
    let afresh = server.client.log_in_at_relay(&address, true).await.unwrap();
    let (begun, login) = login_of(afresh);
    assert!(begun);
    assert_ne!(login.attempt, first.1.attempt);
    relay.approve(&login.instructions.unwrap().user_code, "2", "hubot");
    let ended = server.client.follow_relay_login(&address).await.unwrap();
    assert!(ended.instructions.is_none());
    assert!(matches!(ended.outcome, RelayLoginOutcome::Done { .. }));
    assert_eq!(
        server
            .relay(&address)
            .await
            .unwrap()
            .account
            .unwrap()
            .username,
        "hubot"
    );
    server.shutdown().await;
}

/// The one way to begin a login is the one that cannot end another.
#[tokio::test]
async fn no_route_begins_a_login_regardless() {
    let machine = Machine::new("no-other-route");
    machine
        .succeed(&["relay", "add", "https://relay.example.com"])
        .await;
    let descriptor = crate::support::read_runtime_descriptor(
        machine
            .servers
            .state_dir()
            .join(machine.channel)
            .join("runtime.json"),
    );
    let begun = crate::support::loopback_client()
        .post(format!(
            "{}/v1/relays/https:%2F%2Frelay.example.com/login",
            descriptor.base_url
        ))
        .bearer_auth(&descriptor.token)
        .send()
        .await
        .unwrap();
    assert_eq!(begun.status(), reqwest::StatusCode::METHOD_NOT_ALLOWED);
}

/// Waits to be told of the Invite standing as `reached` says.
async fn told_invite(
    server: &mut TestServer,
    reached: impl Fn(&InviteStanding) -> bool,
) -> InviteStanding {
    timeout(PROGRESS_DEADLINE, async {
        loop {
            match server.client.next().await {
                Some(ManagedEvent::InviteStanding(standing)) if reached(&standing) => {
                    return standing;
                }
                Some(_) => {}
                None => panic!("the Client stopped hearing from its Server"),
            }
        }
    })
    .await
    .expect("told how the Invite stands")
}

/// A Client showing an Invite hears what became of it, with nothing in what it
/// hears that could redeem anything: a later one replacing it, and it running out.
#[tokio::test]
async fn a_client_is_told_of_an_invite_replaced_or_expired_by_any_hand() {
    let mut server = TestServer::with_timings(
        "invite-standing",
        ServerTimings {
            invite_ttl: Duration::from_millis(200),
            ..super::relay_timings()
        },
    )
    .await;
    server.serve().await;
    let at = Way::Direct(server.listening_at().expect("the listener is open"));
    let issue = |ways: Vec<Way>| IssueInviteRequest::offering(ways);

    let first = server
        .client
        .issue_invite(issue(vec![at.clone()]))
        .await
        .unwrap();
    let told = told_invite(&mut server, |told| told.serial == first.serial).await;
    assert_eq!(told.state, InviteState::Standing);
    let live = told.live.as_ref().unwrap();
    assert_eq!(live.ways, first.ways);
    assert_eq!(live.expires_at, first.expires_at);
    assert!(
        !serde_json::to_string(&told)
            .unwrap()
            .contains(&first.invite.0)
    );
    assert_eq!(
        serde_json::to_value(&told).unwrap(),
        json!({ "bound": [], "serial": first.serial, "state": "standing", "live": {
            "expires_at": first.expires_at, "ways": first.ways, "grant": live.grant,
            "network": null,"configured_hostnames": [],"automatic_addresses":[server.listening_at().unwrap()]
        }}),
        "no token and no code"
    );

    // By whichever hand: this one is the route `shaman serve invite` comes to.
    let mut checked = issue(vec![at]);
    checked.reviewed_invite = Some(first.serial);
    let second = server.client.issue_invite(checked.clone()).await.unwrap();
    assert!(server.client.issue_invite(checked).await.is_err());
    assert!(
        server
            .client
            .administration()
            .end_invite(first.serial)
            .await
            .is_err()
    );
    assert!(second.serial > first.serial);
    told_invite(&mut server, |told| told.serial == second.serial).await;

    let expired = told_invite(&mut server, |told| told.state != InviteState::Standing).await;
    assert_eq!(
        expired,
        InviteStanding {
            bound: vec![],
            serial: second.serial,
            state: InviteState::Expired,
            live: None,
            redeemed_by: None,
        }
    );
    server.shutdown().await;
}

/// Spending it, or Serving stopping, says so too, of an Invite with no code.
#[tokio::test]
async fn a_client_is_told_of_an_invite_spent_or_discarded() {
    let mut workstation = TestServer::start("invite-standing-spent").await;
    let laptop = TestServer::start("invite-standing-spent-laptop").await;
    workstation.serve().await;
    let at = Way::Direct(workstation.listening_at().expect("the listener is open"));

    let mut review = IssueInviteRequest::offering(vec![at.clone()])
        .granting(shaman::protocol::PeerGrantPreset::Observe.grant());
    review.reviewed_invite = Some(0);
    let issued = workstation
        .client
        .issue_invite(review.clone())
        .await
        .unwrap();
    assert!(workstation.client.issue_invite(review).await.is_err());
    assert!(workstation.client.list_peers().await.unwrap().is_empty());
    let redeem = || RedeemInviteRequest {
        invite: issued.invite.clone(),
        name: Some("workstation".to_owned()),
        ways: Vec::new(),
        pair_back: false,
        network_sharing: None,
        network_sharing_reviewed: false,
        acked_serving_share: None,
        pair_back_grant: None,
        pair_back_network_sharing: None,
        pair_back_reviewed: false,
    };
    laptop.client.redeem_invite(redeem()).await.unwrap();
    let other = TestServer::start("invite-second-reader").await;
    assert!(other.client.redeem_invite(redeem()).await.is_err());
    other.shutdown().await;
    let told = told_invite(&mut workstation, |told| told.state != InviteState::Standing).await;
    let paired = workstation.client.list_peers().await.unwrap();
    assert_eq!(paired.len(), 1, "{paired:?}");
    assert_eq!(
        (told.serial, told.state),
        (issued.serial, InviteState::Spent)
    );
    assert_eq!(
        paired[0].grant.grant(),
        Some(shaman::protocol::PeerGrantPreset::Observe.grant())
    );
    let redeemed_by = told.redeemed_by.expect("it says which Peer paired");
    assert_eq!(redeemed_by.id, paired[0].id);
    assert_eq!(redeemed_by.name, paired[0].name);
    assert_eq!(redeemed_by.paired_at, paired[0].paired_at);

    let issued = workstation
        .client
        .issue_invite(IssueInviteRequest::offering(vec![at]))
        .await
        .unwrap();
    workstation
        .client
        .mutate_setting(SettingMutation::ServingEnabled { value: Some(false) })
        .await
        .unwrap();
    let told = told_invite(&mut workstation, |told| {
        told.serial == issued.serial && told.state != InviteState::Standing
    })
    .await;
    assert_eq!(told.state, InviteState::Discarded);
    let saved = workstation.client.list_peers().await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, paired[0].id);
    assert_eq!(saved[0].grant, paired[0].grant);
    laptop.shutdown().await;
    workstation.shutdown().await;
}

/// A machine whose identity key is refused for good — its marker naming
/// another platform's hardware, as a data directory copied from another
/// machine does — says so in each command that needs the key, on standard
/// error, with what starting again would end and the command that does it,
/// asking nothing.
#[tokio::test]
async fn commands_needing_a_key_refused_for_good_say_how_to_start_again() {
    let relay = TestRelay::start().await;
    let other = TestRelay::start().await;
    let (address, other_address) = (relay.address(), other.address());
    let machine = Machine::new("refused-key");
    machine.log_in(&relay, &address).await;
    machine
        .succeed(&["relay", "serve-through", &address, "on"])
        .await;
    machine.succeed(&["relay", "add", &other_address]).await;
    machine.succeed(&["server", "stop"]).await;
    let data_dir = machine.servers.state_dir().join(machine.channel);
    let seed_path = crate::support::serving_connection::identity_seed_path_in(&data_dir);
    std::fs::remove_file(&seed_path).expect("a key was made in the file");
    let foreign_storage = if cfg!(target_os = "macos") {
        json!({
            "kind": "windows_software_ksp",
            "item": "6f9619ff-8b86-d011-b42d-00c04fc964ff"
        })
    } else {
        json!({
            "kind": "macos_keychain",
            "item": "6f9619ff-8b86-d011-b42d-00c04fc964ff"
        })
    };
    std::fs::write(
        data_dir.join("server-identity.json"),
        json!({
            "format": 1,
            "strategy": "software",
            "algorithm": "ml_dsa_87",
            "fingerprint": "a".repeat(64),
            "storage": foreign_storage,
        })
        .to_string(),
    )
    .unwrap();

    let refused = machine
        .exits(FAILED, &["serve", "invite", "--no-addresses"])
        .await;
    let told = said(&refused.stderr);
    assert_eq!(said(&refused.stdout), "", "no invite is printed");
    assert!(
        told.contains(
            "Error: The identity record references hardware or storage from another platform"
        ) && told.contains(
            "To start again with a new identity, ending 0 peers, 0 remotes and 1 relay \
                 login: `shaman server identity reset --yes`"
        ),
        "{told}"
    );

    let refused = machine
        .exits(FAILED, &["relay", "login", &other_address])
        .await;
    let told = said(&refused.stderr);
    assert!(
        told.contains(&format!(
            "Error: Could not begin a login at {other_address}"
        )) && told.contains("`shaman server identity reset --yes`"),
        "{told}"
    );
}

/// Picker (`prepare_serving`) and CLI (`offer_invite`) share the single
/// injectable live direct-address source: zero polling while the listener is
/// closed, port-zero binds use the actual bound port, mapped IPv4 normalizes,
/// link-local / loopback / down interfaces are excluded, interface changes
/// refresh consistently, link-local-only yields `NoAddress`, overflow rejects
/// with a remedy without truncating, and loopback HTTP Relays remain usable.
#[tokio::test]
async fn picker_and_cli_share_live_direct_addresses_without_polling_when_closed() {
    use std::{
        future::Future,
        net::{IpAddr, Ipv4Addr, SocketAddr},
        pin::Pin,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use shaman::server::{InterfaceAddress, InterfaceScanner};

    struct ControllableScanner {
        calls: AtomicUsize,
        current: Mutex<std::io::Result<Vec<InterfaceAddress>>>,
    }

    impl ControllableScanner {
        fn new(initial: Vec<InterfaceAddress>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                current: Mutex::new(Ok(initial)),
            })
        }

        fn set(&self, next: std::io::Result<Vec<InterfaceAddress>>) {
            *self.current.lock().unwrap() = next;
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Acquire)
        }
    }

    impl InterfaceScanner for ControllableScanner {
        fn scan(
            &self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>
        {
            self.calls.fetch_add(1, Ordering::AcqRel);
            let snapshot = match &*self.current.lock().unwrap() {
                Ok(list) => Ok(list.clone()),
                Err(err) => Err(std::io::Error::new(err.kind(), err.to_string())),
            };
            Box::pin(async move { snapshot })
        }
    }

    let iface = |name: &str, ip: &str, is_up: bool| InterfaceAddress {
        name: name.to_owned(),
        ip: ip.parse().unwrap(),
        is_up,
        scope_id: Some(2),
    };

    let scanner = ControllableScanner::new(vec![
        iface("en0", "192.168.1.20", true),
        iface("en0", "::ffff:192.168.1.20", true),
        iface("utun4", "100.64.0.7", true),
        iface("en0", "fe80::1", true),
        iface("en0", "169.254.4.5", true),
        iface("en1", "10.0.0.8", false),
        iface("lo0", "127.0.0.1", true),
    ]);

    let relay = TestRelay::start().await;
    let relay_addr = relay.address();
    let timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        ..ServerTimings::default()
    }
    .with_relay_retry_backoff(Duration::from_millis(5), Duration::from_millis(25))
    .with_direct_address_refresh_interval(Duration::from_millis(25))
    .with_direct_address_scanner(scanner.clone());
    let server = TestServer::with_timings("live-direct-consistency", timings).await;

    // Configure IPv4 wildcard + port 0, keeping listener off first.
    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(Ipv4Addr::UNSPECIFIED.into()),
        },
        SettingMutation::ServingListener { value: Some(false) },
    ] {
        server.client.mutate_setting(mutation).await.unwrap();
    }
    server.client.add_relay(relay_addr.clone()).await.unwrap();
    server.log_in(&relay, "1", "octocat").await;
    server
        .client
        .set_relay_serve_through(&relay_addr, true)
        .await
        .unwrap();

    // While listener is closed: zero OS interface scans, even across prepare_serving,
    // offer_invite (loopback HTTP relay exception still works!), and multiple refresh intervals.
    let prep_closed = server.client.prepare_serving().await.unwrap();
    assert!(prep_closed.addresses.is_empty());
    let relay_only = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(relay_only) = relay_only else {
        panic!("expected loopback HTTP relay invite while listener off: {relay_only:?}");
    };
    assert_eq!(relay_only.issued.ways, vec![Way::Relay(relay_addr.clone())]);
    assert_eq!(relay_only.left_out, vec![WayLeftOut::ListenerOff]);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        scanner.calls(),
        0,
        "zero network polling while the listener is closed"
    );

    // Turn listener on: binds wildcard on OS-assigned port != 0 and scans immediately.
    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .unwrap();
    let bound_port = server.listening_at().expect("listener is open").port();
    assert_ne!(bound_port, 0);
    assert!(scanner.calls() >= 1);

    let expected_initial = vec![
        Way::Direct(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 7)),
            bound_port,
        )),
        Way::Direct(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
            bound_port,
        )),
    ];
    let prep = server.client.prepare_serving().await.unwrap();
    assert_eq!(prep.addresses, expected_initial);

    let cli = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(cli) = cli else {
        panic!("expected issued invite: {cli:?}");
    };
    assert_eq!(
        cli.issued.ways, expected_initial,
        "picker and CLI offer the exact same live direct addresses"
    );

    // Link-local-only interfaces -> authoritative empty list withdraws automatic IPs!
    scanner.set(Ok(vec![
        iface("en0", "fe80::1", true),
        iface("en0", "169.254.9.9", true),
    ]));
    let prep_ll = server.client.prepare_serving().await.unwrap();
    assert!(prep_ll.addresses.is_empty());
    let cli_ll = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(
        cli_ll,
        InviteOfferAnswer::NothingToOffer {
            serving: None,
            why: vec![WayLeftOut::NoAddress],
        }
    );

    // Closing the listener stops polling again.
    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .unwrap();
    let calls_after_close = scanner.calls();
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        scanner.calls(),
        calls_after_close,
        "closing listener stops periodic polling immediately"
    );

    // Re-opening into a 65-IP overflow (first scan for the new listener) fails
    // explicitly with a remedy instead of truncating.
    let overflow_ifaces: Vec<InterfaceAddress> = (0..65_usize)
        .map(|i| InterfaceAddress {
            name: format!("eth{i}"),
            ip: IpAddr::V4(Ipv4Addr::new(10, 5, 0, u8::try_from(i + 1).unwrap())),
            is_up: true,
            scope_id: None,
        })
        .collect();
    scanner.set(Ok(overflow_ifaces));
    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .unwrap();
    let cli_overflow = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap();
    match cli_overflow {
        InviteOfferAnswer::NothingToOffer { why, .. } => {
            assert!(
                matches!(
                    why.as_slice(),
                    [WayLeftOut::AddressesUnknown { reason }]
                        if reason.contains("64") && reason.contains("--no-addresses")
                ),
                "expected overflow remedy in AddressesUnknown, got {why:?}"
            );
        }
        other => panic!("expected NothingToOffer with overflow remedy, got {other:?}"),
    }

    server.shutdown().await;
}

/// On both 65-IP overflow and first-scan I/O error, the picker
/// (`prepare_serving`) and CLI (`offer_invite`) stay consistent: the listener
/// remains open, `wsl_way` and Relays are preserved (never discarded as a
/// listener failure), direct addresses are empty, and both surfaces expose the
/// exact unavailable/overflow reason.
#[tokio::test]
async fn picker_and_cli_preserve_wsl_and_relays_on_overflow_and_first_scan_failure() {
    use std::{
        future::Future,
        net::{IpAddr, Ipv4Addr},
        pin::Pin,
        sync::{Arc, Mutex},
    };

    use shaman::{
        protocol::EnableWslServingRequest,
        server::{InterfaceAddress, InterfaceScanner},
    };
    use shaman_pairing::{VmId, wsl::testing::VirtualWslBus};
    use uuid::Uuid;

    struct ControllableScanner {
        current: Mutex<std::io::Result<Vec<InterfaceAddress>>>,
    }

    impl ControllableScanner {
        fn new(initial: std::io::Result<Vec<InterfaceAddress>>) -> Arc<Self> {
            Arc::new(Self {
                current: Mutex::new(initial),
            })
        }

        fn set(&self, next: std::io::Result<Vec<InterfaceAddress>>) {
            *self.current.lock().unwrap() = next;
        }
    }

    impl InterfaceScanner for ControllableScanner {
        fn scan(
            &self,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<InterfaceAddress>>> + Send + 'static>>
        {
            let snapshot = match &*self.current.lock().unwrap() {
                Ok(list) => Ok(list.clone()),
                Err(err) => Err(std::io::Error::new(err.kind(), err.to_string())),
            };
            Box::pin(async move { snapshot })
        }
    }

    let overflow_ifaces: Vec<InterfaceAddress> = (0..65_usize)
        .map(|i| InterfaceAddress {
            name: format!("eth{i}"),
            ip: IpAddr::V4(Ipv4Addr::new(10, 6, 0, u8::try_from(i + 1).unwrap())),
            is_up: true,
            scope_id: None,
        })
        .collect();
    let scanner = ControllableScanner::new(Ok(overflow_ifaces.clone()));
    let bus = VirtualWslBus::new(VmId(Uuid::new_v4()));
    let relay = TestRelay::start().await;
    let relay_addr = relay.address();

    let timings = ServerTimings {
        shutdown_grace: Duration::from_millis(5),
        ..ServerTimings::default()
    }
    .with_relay_retry_backoff(Duration::from_millis(5), Duration::from_millis(25))
    .with_direct_address_refresh_interval(Duration::from_secs(60))
    .with_direct_address_scanner(scanner.clone())
    .with_wsl_transport(bus.windows_transport());
    let server = TestServer::with_timings("picker-cli-scan-unavailable", timings).await;

    for mutation in [
        SettingMutation::ServingPort { value: Some(0) },
        SettingMutation::ServingBindAddress {
            value: Some(Ipv4Addr::UNSPECIFIED.into()),
        },
        SettingMutation::ServingListener { value: Some(true) },
    ] {
        server.client.mutate_setting(mutation).await.unwrap();
    }
    server.client.add_relay(relay_addr.clone()).await.unwrap();
    server.log_in(&relay, "1", "octocat").await;
    server
        .client
        .set_relay_serve_through(&relay_addr, true)
        .await
        .unwrap();

    // Enable WSL serving alongside the open wildcard TCP listener and Relay.
    let wsl_enabled = server
        .client
        .enable_wsl_serving(EnableWslServingRequest {
            distro: Some("Ubuntu".to_owned()),
            host_only: false,
        })
        .await
        .expect("enable WSL serving");
    let expected_wsl_way = wsl_enabled
        .wsl_way
        .expect("WSL serving reports its live Way::Wsl");
    assert!(
        server.listening_at().is_some(),
        "TCP listener remains open on overflow"
    );

    // 1. Overflow (65 IPs): picker preserves wsl_way and reports overflow reason.
    let prep_overflow = server
        .client
        .prepare_serving()
        .await
        .expect("prepare_serving succeeds on overflow while preserving WSL/Relays");
    assert!(prep_overflow.addresses.is_empty());
    assert_eq!(prep_overflow.wsl_way, Some(expected_wsl_way.clone()));
    let overflow_reason = prep_overflow
        .addresses_unavailable
        .as_deref()
        .expect("picker surfaces overflow reason");
    assert!(
        overflow_reason.contains("64") && overflow_reason.contains("--no-addresses"),
        "expected overflow remedy from picker, got {overflow_reason:?}"
    );

    // CLI with Relay + WSL also preserves both and reports AddressesUnknown with the same remedy.
    let cli_overflow = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(cli_overflow) = cli_overflow else {
        panic!("expected Issued invite with Relay + WSL on overflow, got {cli_overflow:?}");
    };
    assert_eq!(
        cli_overflow.issued.ways,
        vec![expected_wsl_way.clone(), Way::Relay(relay_addr.clone())]
    );
    assert!(
        matches!(
            cli_overflow.left_out.as_slice(),
            [WayLeftOut::AddressesUnknown { reason }]
                if reason.contains("64") && reason.contains("--no-addresses")
        ),
        "expected overflow AddressesUnknown from CLI, got {:?}",
        cli_overflow.left_out
    );

    // 2. First-scan I/O error (close + reopen into scan failure): picker and CLI
    //    again preserve wsl_way and Relay and report the scan error consistently.
    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .unwrap();
    scanner.set(Err(std::io::Error::other(
        "simulated interface scan failure",
    )));
    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .unwrap();
    assert!(
        server.listening_at().is_some(),
        "TCP listener remains open on first-scan I/O failure"
    );

    let prep_error = server
        .client
        .prepare_serving()
        .await
        .expect("prepare_serving succeeds on first-scan failure while preserving WSL/Relays");
    assert!(prep_error.addresses.is_empty());
    assert_eq!(prep_error.wsl_way, Some(expected_wsl_way.clone()));
    let error_reason = prep_error
        .addresses_unavailable
        .as_deref()
        .expect("picker surfaces first-scan error");
    assert!(
        error_reason.contains("simulated interface scan failure"),
        "expected scan error from picker, got {error_reason:?}"
    );

    let cli_error = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::Every,
            wsl: Some(true),
            grant: Default::default(),
        })
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(cli_error) = cli_error else {
        panic!("expected Issued invite with Relay + WSL on first-scan failure, got {cli_error:?}");
    };
    assert_eq!(
        cli_error.issued.ways,
        vec![expected_wsl_way, Way::Relay(relay_addr)]
    );
    assert!(
        matches!(
            cli_error.left_out.as_slice(),
            [WayLeftOut::AddressesUnknown { reason }]
                if reason.contains("simulated interface scan failure")
        ),
        "expected scan error AddressesUnknown from CLI, got {:?}",
        cli_error.left_out
    );

    // 3. Even when `serving.hostnames` is configured, overflow (> 64 IPs) and
    //    scan failures must STILL be surfaced in `left_out` (never silently dropped).
    server
        .client
        .mutate_setting(SettingMutation::ServingHostnames {
            value: Some(vec!["home.example".to_owned()]),
        })
        .await
        .unwrap();
    let cli_hostnames_scan_err = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(cli_hostnames_scan_err) = cli_hostnames_scan_err else {
        panic!(
            "expected Issued invite with configured hostname on scan failure, got {cli_hostnames_scan_err:?}"
        );
    };
    assert!(
        matches!(
            cli_hostnames_scan_err.left_out.as_slice(),
            [WayLeftOut::AddressesUnknown { reason }]
                if reason.contains("simulated interface scan failure")
        ),
        "configured hostnames must not hide interface scan failures, got {:?}",
        cli_hostnames_scan_err.left_out
    );

    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(false) })
        .await
        .unwrap();
    scanner.set(Ok(overflow_ifaces));
    server
        .client
        .mutate_setting(SettingMutation::ServingListener { value: Some(true) })
        .await
        .unwrap();
    let cli_hostnames_overflow = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: Vec::new(),
            manual_addresses: Vec::new(),
            relays: InviteRelays::None,
            wsl: Some(false),
            grant: Default::default(),
        })
        .await
        .unwrap();
    let InviteOfferAnswer::Issued(cli_hostnames_overflow) = cli_hostnames_overflow else {
        panic!(
            "expected Issued invite with configured hostname on overflow, got {cli_hostnames_overflow:?}"
        );
    };
    assert!(
        matches!(
            cli_hostnames_overflow.left_out.as_slice(),
            [WayLeftOut::AddressesUnknown { reason }]
                if reason.contains("64") && reason.contains("--no-addresses")
        ),
        "configured hostnames must not hide 65-IP overflow, got {:?}",
        cli_hostnames_overflow.left_out
    );

    server.shutdown().await;
}

#[tokio::test]
async fn reviewed_serving_reports_an_unreadable_key_without_persisting_activation() {
    let mut server = TestServer::start("reviewed-serving-key").await;
    let snapshot = server.listen(false).await.unwrap();
    std::fs::write(
        server
            .state
            .path()
            .join(&server.channel)
            .join("server-identity.json"),
        b"{corrupt json",
    )
    .unwrap();
    server.restart().await;
    let local = server.client.administration();
    let review = shaman::protocol::ServingReview::new(
        &snapshot.settings.serving,
        &server.client.list_relays().await.unwrap(),
        None,
    );
    let refusal = local.prepare_reviewed_serving(&review).await.unwrap_err();
    let failure = refusal.downcast_ref::<SessionError>().unwrap();
    assert!(failure.identity_problem.is_some(), "{failure:?}");
    assert!(!server.client.serving_standing().await.unwrap().enabled);
    server.shutdown().await;
}

#[tokio::test]
async fn reviewed_serving_serializes_competing_clients_and_rejects_preparation_after_stop() {
    let server = TestServer::start("reviewed-serving").await;
    let local = server.client.administration();
    let identity = local
        .ensure_identity(Default::default())
        .await
        .unwrap()
        .status;
    let listing = server.client.list_relays().await.unwrap();
    let snapshot = server.listen(false).await.unwrap();
    let review = shaman::protocol::ServingReview::new(
        &snapshot.settings.serving,
        &listing,
        identity.record.as_ref(),
    );
    let mut stale = review.clone();
    stale.fingerprint = Some("obsolete".into());
    assert!(local.prepare_reviewed_serving(&stale).await.is_err());
    assert!(!server.client.serving_standing().await.unwrap().enabled);
    let (first, second) = tokio::join!(
        local.prepare_reviewed_serving(&review),
        local.prepare_reviewed_serving(&review)
    );
    assert_ne!(first.is_ok(), second.is_ok(), "{first:?} {second:?}");
    // The listener is disabled and there are no relays to offer.
    let offer = server
        .client
        .offer_invite(OfferInviteRequest {
            addresses: true,
            hostnames: vec![],
            manual_addresses: vec![],
            relays: InviteRelays::Every,
            wsl: None,
            grant: Default::default(),
        })
        .await
        .unwrap();
    assert!(matches!(offer, InviteOfferAnswer::NothingToOffer { .. }));
    assert!(server.client.serving_standing().await.unwrap().enabled);
    let mut running = review;
    running.settings.enabled = true;
    server.stop_serving().await;
    assert!(local.prepare_reviewed_serving(&running).await.is_err());
    assert!(!server.client.serving_standing().await.unwrap().enabled);
    server.shutdown().await;
}

#[tokio::test]
async fn reviewed_serving_lost_reply_leaves_saved_preference_and_reports_failed_listener() {
    let mut server = TestServer::start("lost-serving-reply").await;
    let local = server.client.administration();
    let identity = local
        .ensure_identity(Default::default())
        .await
        .unwrap()
        .status;
    let occupied = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    local
        .mutate_setting(SettingMutation::ServingBindAddress {
            value: Some(std::net::Ipv4Addr::LOCALHOST.into()),
        })
        .await
        .unwrap();
    let snapshot = local
        .mutate_setting(SettingMutation::ServingPort {
            value: Some(occupied.local_addr().unwrap().port()),
        })
        .await
        .unwrap();
    let review = shaman::protocol::ServingReview::new(
        &snapshot.settings.serving,
        &server.client.list_relays().await.unwrap(),
        identity.record.as_ref(),
    );
    let descriptor = server.server.as_ref().unwrap().descriptor();
    // Discard the reply without decoding it. The observing client learns
    // both the saved change and the partial failure through its own stream.
    drop(
        crate::support::loopback_client()
            .post(format!("{}/v1/pairing/serving", descriptor.base_url))
            .bearer_auth(&descriptor.token)
            .json(&review)
            .send()
            .await
            .unwrap(),
    );
    let standing = server.client.serving_standing().await.unwrap();
    assert!(standing.enabled);
    timeout(PROGRESS_DEADLINE, async {
        while let Some(event) = server.client.next().await {
            if let ManagedEvent::ServingListener(
                shaman::protocol::ListenerState::Failed { .. },
                true,
            ) = event
            {
                return;
            }
        }
        panic!("local stream ended");
    })
    .await
    .unwrap();
    server.stop_serving().await;
    server.shutdown().await;
}

#[tokio::test]
async fn reviewed_invite_grants_are_applied_only_once_and_secrets_stay_out_of_logs() {
    use shaman::protocol::{PeerCapability, PeerGrant, PeerGrantPreset, PostureCeiling};
    let captured = super::Captured::default();
    let writer = captured.clone();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish(),
    );
    tracing::info!("capturing invite logs");
    for grant in [
        PeerGrantPreset::Operate.grant(),
        PeerGrantPreset::Full.grant(),
        PeerGrant::new([PeerCapability::UsageRead], PostureCeiling::Ask),
        PeerGrant::new([], PostureCeiling::Ask),
    ] {
        let mut workstation = TestServer::start("invite-standing-spent").await;
        let laptop = TestServer::start("invite-standing-spent-laptop").await;
        workstation.serve().await;
        let at = Way::Direct(workstation.listening_at().expect("the listener is open"));

        let mut review = IssueInviteRequest::offering(vec![at.clone()])
            .granting(grant.clone())
            .with_reviewed_sharing(false, true, true);
        review.reviewed_invite = Some(0);
        let issued = workstation
            .client
            .issue_invite(review.clone())
            .await
            .unwrap();
        assert!(workstation.client.issue_invite(review).await.is_err());
        assert!(workstation.client.list_peers().await.unwrap().is_empty());
        let redeem = || RedeemInviteRequest {
            invite: issued.invite.clone(),
            name: Some("workstation".to_owned()),
            ways: Vec::new(),
            pair_back: false,
            network_sharing: None,
            network_sharing_reviewed: true,
            acked_serving_share: None,
            pair_back_grant: None,
            pair_back_network_sharing: None,
            pair_back_reviewed: false,
        };
        laptop.client.redeem_invite(redeem()).await.unwrap();
        let other = TestServer::start("invite-second-reader").await;
        assert!(other.client.redeem_invite(redeem()).await.is_err());
        other.shutdown().await;
        let told = told_invite(&mut workstation, |told| told.state != InviteState::Standing).await;
        let paired = workstation.client.list_peers().await.unwrap();
        assert_eq!(paired.len(), 1, "{paired:?}");
        assert_eq!(
            (told.serial, told.state),
            (issued.serial, InviteState::Spent)
        );
        assert_eq!(paired[0].grant.grant(), Some(grant));

        laptop.shutdown().await;
        workstation.shutdown().await;
        let logs = captured.0.lock().unwrap();
        let logs = String::from_utf8_lossy(&logs);
        assert!(logs.contains("capturing invite logs"));
        assert!(!logs.contains(&issued.invite.0));
    }
}
