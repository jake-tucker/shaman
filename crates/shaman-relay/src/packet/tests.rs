mod websocket;

use super::*;
use crate::{
    Admission, AdmissionRule, Identity, RelayConfig, RunningRelay, ScriptedProvider, start,
};
use futures_util::FutureExt;
use shaman_identity::{IdentityKind, IdentitySigner, SignContext, testing::deterministic_signer};
use shaman_relay_protocol::v3::{Bytes, Opening};
use std::num::NonZeroU32;

const ADDRESS: &str = "https://relay.example";

async fn run(dir: &tempfile::TempDir, cap: u32, lines: usize) -> RunningRelay {
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    start_with(dir, cap, lines, provider, |config| config).await
}

async fn start_with(
    dir: &tempfile::TempDir,
    cap: u32,
    lines: usize,
    provider: Arc<ScriptedProvider>,
    configure: impl FnOnce(RelayConfig) -> RelayConfig,
) -> RunningRelay {
    let config = RelayConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        dir.path().join("relay.db"),
        ADDRESS,
    )
    .with_verifications_at_once(NonZeroU32::MIN)
    .with_verification_queue_capacity(0)
    .with_connection_log(std::io::sink())
    .with_connection_log_capacity(lines)
    .with_joined_connections_per_account(NonZeroU32::new(cap).unwrap())
    .with_admission(Admission::by([provider.clone() as Arc<dyn AdmissionRule>]));
    start(configure(config), provider).await.unwrap()
}

struct Device {
    signer: IdentitySigner,
    account: i64,
}

impl Device {
    async fn login(relay: &Relay, seed: u8, subject: &str) -> Self {
        let signer = deterministic_signer(IdentityKind::SoftwareMlDsa87, [seed; 32]);
        let identity = Identity {
            subject: subject.into(),
            username: subject.into(),
        };
        let account = relay
            .store
            .record_login_v2(
                "fixture",
                identity,
                signer.identity(),
                "fixture".into(),
                relay.clock.now(),
                relay.logins_per_account,
            )
            .await
            .unwrap()
            .unwrap()
            .id;
        Self { signer, account }
    }
    fn join(&self) -> S {
        S::PacketJoin {
            server: self.signer.fingerprint(),
        }
    }
    async fn prove<'a>(
        &self,
        relay: &'a Relay,
        hint: i64,
        role: Role,
    ) -> Result<Proven<'a>, Refusal> {
        self.prove_both(relay, hint, role)
            .await
            .map(|(proven, _)| proven)
    }
    async fn prove_both<'a>(
        &self,
        relay: &'a Relay,
        hint: i64,
        role: Role,
    ) -> Result<(Proven<'a>, Control), Refusal> {
        let (opening, hello) = Opening::start(&self.signer, ADDRESS, true);
        let (challenge, reply) = relay.packet_challenge(
            "192.0.2.1".parse().unwrap(),
            hint,
            Some(&self.signer.fingerprint().to_hex()),
            &hello,
        )?;
        let (pending, proof) = opening.answer(&reply, &SignContext::local()).await.unwrap();
        let (socket, reply) = challenge.prove(proof, role).await?;
        let control = pending.finish(&reply).unwrap();
        assert!(control.packets());
        Ok((socket, control))
    }
    async fn open<'a>(&self, relay: &'a Relay) -> Proven<'a> {
        self.prove(relay, self.account, Role::Serving)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn exhausted_socket_ids_refuse_without_replacing_a_live_wait() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let server = Device::login(&relay, 1, "one").await;
    relay.packets.0.lock().unwrap().next = u64::MAX - 1;
    let mut wait = server.wait(&relay).await;
    assert_eq!(
        server.request(&relay, S::PacketWait).await.err(),
        Some(Refusal::Unavailable)
    );
    assert_eq!(relay.packets.0.lock().unwrap().next, u64::MAX);
    assert!(wait.next().now_or_never().is_none());
}

#[tokio::test]
async fn a_hint_never_grants_standing_and_a_phone_cannot_wait() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let phone = Device::login(&relay, 1, "one").await;
    let other = Device::login(&relay, 2, "two").await;
    assert_eq!(
        phone
            .prove(&relay, other.account, Role::CallerOnly)
            .await
            .err(),
        Some(Refusal::Unavailable)
    );
    let socket = phone
        .prove(&relay, phone.account, Role::CallerOnly)
        .await
        .unwrap();
    assert_eq!(
        socket.request(S::PacketWait).await.err(),
        Some(Refusal::Unexpected)
    );
    let mut wait = other.request(&relay, S::PacketWait).await.unwrap();
    assert!(matches!(wait.next().await, Some(R::PacketWaiting)));
    wait.acknowledged().unwrap();
    assert_eq!(
        phone.request(&relay, other.join()).await.err(),
        Some(Refusal::DifferentAccounts)
    );
    assert_eq!(
        running.workload_metrics().unwrap().verification.succeeded,
        4
    );
}

impl Device {
    async fn request(&self, relay: &Relay, message: S) -> Result<Socket, Refusal> {
        self.open(relay).await.request(message).await
    }

    async fn wait(&self, relay: &Relay) -> Socket {
        let mut socket = self.request(relay, S::PacketWait).await.unwrap();
        assert!(matches!(socket.next().await, Some(R::PacketWaiting)));
        socket.acknowledged().unwrap();
        socket
    }
}

async fn reach(wait: &mut Socket) -> Token<32> {
    let Some(R::PacketReach { join }) = wait.next().await else {
        panic!("expected a reach")
    };
    join
}

async fn joined(socket: &mut Socket) -> Recovery {
    let Some(R::PacketJoined { recovery }) = socket.next().await else {
        panic!("expected a join")
    };
    recovery
}

#[tokio::test]
async fn only_the_target_can_accept_once_and_the_wait_is_independent() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 2).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    assert_eq!(
        caller.request(&relay, S::PacketAccept { join }).await.err(),
        Some(Refusal::NotWaiting)
    );
    let a = server.open(&relay).await;
    let b = server.open(&relay).await;
    let (a, b) = tokio::join!(
        a.request(S::PacketAccept { join }),
        b.request(S::PacketAccept { join })
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let mut accepted = a.or(b).unwrap();
    let left = joined(&mut call).await;
    let right = joined(&mut accepted).await;
    assert!(left.association == right.association && left.leg != right.leg);
    drop(wait);
    assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
    drop(call);
    assert!(accepted.next().await.is_none());
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
}

async fn connect(
    relay: &Relay,
    caller: &Device,
    server: &Device,
    wait: &mut Socket,
) -> (Socket, Socket, Recovery) {
    let mut call = caller.request(relay, server.join()).await.unwrap();
    let join = reach(wait).await;
    let mut accepted = server
        .request(relay, S::PacketAccept { join })
        .await
        .unwrap();
    let recovery = joined(&mut call).await;
    joined(&mut accepted).await;
    (call, accepted, recovery)
}

#[tokio::test]
async fn standby_and_lost_owners_keep_their_place_until_replaced_or_cut() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 2).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, mut serving, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    assert_eq!(
        caller.request(&relay, server.join()).await.err(),
        Some(Refusal::CapReached {
            cap: Cap::JoinedConnections,
            limit: 1
        })
    );
    call.lost().unwrap();
    assert_eq!(
        caller.request(&relay, server.join()).await.err(),
        Some(Refusal::CapReached {
            cap: Cap::JoinedConnections,
            limit: 1
        })
    );
    assert_eq!(
        server
            .request(&relay, S::PacketRecover { recovery })
            .await
            .err(),
        Some(Refusal::NotWaiting)
    );
    let mut replacement = caller
        .request(&relay, S::PacketRecover { recovery })
        .await
        .unwrap();
    let Some(R::PacketRecovered { recovery: new }) = replacement.next().await else {
        panic!("expected replacement")
    };
    assert!(new.generation.get() == 2 && new.credential != recovery.credential);
    replacement.lost().unwrap();
    assert_eq!(
        caller
            .request(&relay, S::PacketRecover { recovery })
            .await
            .err(),
        Some(Refusal::Unexpected)
    );
    relay
        .packets
        .stop_serving(server.account, server.signer.fingerprint());
    assert!(serving.next().await.is_none());
    assert!(wait.next().await.is_none());
    assert_eq!(
        caller
            .request(&relay, S::PacketRecover { recovery: new })
            .await
            .err(),
        Some(Refusal::NotWaiting)
    );
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
}

#[tokio::test]
async fn full_log_or_account_refuses_before_reach_and_cancellation_returns_both() {
    for (cap, lines) in [(1, 2), (2, 1)] {
        let dir = tempfile::tempdir().unwrap();
        let running = run(&dir, cap, lines).await;
        let relay = running.relay.upgrade().unwrap();
        let caller = Device::login(&relay, 1, "one").await;
        let server = Device::login(&relay, 2, "one").await;
        let mut wait = server.wait(&relay).await;
        let call = caller.request(&relay, server.join()).await.unwrap();
        let join = reach(&mut wait).await;
        assert_eq!(
            caller.request(&relay, server.join()).await.err(),
            Some(if cap == 1 {
                Refusal::CapReached {
                    cap: Cap::JoinedConnections,
                    limit: 1,
                }
            } else {
                Refusal::Unavailable
            })
        );
        assert!(wait.next().now_or_never().is_none());
        drop(call);
        assert_eq!(
            server.request(&relay, S::PacketAccept { join }).await.err(),
            Some(Refusal::NotWaiting)
        );
        let _call = caller.request(&relay, server.join()).await.unwrap();
        reach(&mut wait).await;
    }
}

#[tokio::test]
async fn pending_limit_is_per_destination_across_both_join_types() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 32, 32).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let fp = server.signer.fingerprint();
    let _bytes = relay.joiner.wait(fp.as_bytes().to_vec());
    let ask = || {
        relay.joiner.ask(
            fp.as_bytes(),
            caller.signer.fingerprint().as_bytes(),
            caller.account,
        )
    };
    let mut pending = (1..JOINS_ASKED_PER_SERVER)
        .map(|_| ask().unwrap())
        .collect::<Vec<_>>();
    let call = caller.request(&relay, server.join()).await.unwrap();
    reach(&mut wait).await;
    assert!(ask().is_err());
    assert_eq!(
        caller.request(&relay, server.join()).await.err(),
        Some(Refusal::NotWaiting)
    );
    pending.pop();
    let _another = caller.request(&relay, server.join()).await.unwrap();
    drop(call);
    assert!(ask().is_ok());
}

#[tokio::test]
async fn a_lapsed_shard_cuts_even_queued_replies_without_disturbing_another_account() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 2).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let other = Device::login(&relay, 3, "two").await;
    let target = Device::login(&relay, 4, "two").await;
    let mut wait = server.wait(&relay).await;
    let mut elsewhere = target.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    assert_eq!(
        target.request(&relay, S::PacketAccept { join }).await.err(),
        Some(Refusal::NotWaiting)
    );
    let mut serving = server
        .request(&relay, S::PacketAccept { join })
        .await
        .unwrap();
    let (_a, _b, _) = connect(&relay, &other, &target, &mut elsewhere).await;
    assert_eq!(running.workload_metrics().unwrap().active_joins, 2);
    crate::admission::refuse(&relay, &relay.checks.begin("fixture", "one"))
        .await
        .unwrap();
    assert!(wait.next().await.is_none());
    assert!(call.next().await.is_none());
    assert!(serving.next().await.is_none());
    assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
}

#[tokio::test]
async fn account_lapse_records_a_cut_for_each_active_or_recovering_association() {
    use std::io::{BufRead, BufReader, Seek};

    let dir = tempfile::tempdir().unwrap();
    let log = tempfile::tempfile().unwrap();
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    let running = start_with(&dir, 2, 2, provider, |config| {
        config.with_connection_log(log.try_clone().unwrap())
    })
    .await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let _active = connect(&relay, &caller, &server, &mut wait).await;
    let (call, _serving, _) = connect(&relay, &caller, &server, &mut wait).await;
    call.lost().unwrap();
    crate::admission::refuse(&relay, &relay.checks.begin("fixture", "one"))
        .await
        .unwrap();
    let status = crate::status::snapshot(&relay, running.address());
    drop(relay);
    running.shutdown().await.unwrap();

    (&log).rewind().unwrap();
    let lines = BufReader::new(log)
        .lines()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(lines.len(), 2);
    for line in lines {
        let summary: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(summary["outcome"], "cut");
    }
    assert_eq!(status["packet_associations"], 0);
    assert_eq!(
        status["traffic"]["completed"],
        serde_json::json!({"cut": 2})
    );
}

#[tokio::test]
async fn removal_between_proof_and_acceptance_or_recovery_rechecks_the_other_login() {
    for recovering in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let running = run(&dir, 1, 1).await;
        let relay = running.relay.upgrade().unwrap();
        let caller = Device::login(&relay, 1, "one").await;
        let server = Device::login(&relay, 2, "one").await;
        let mut wait = server.wait(&relay).await;
        let (mut remaining, socket, request) = if recovering {
            let (call, serving, recovery) = connect(&relay, &caller, &server, &mut wait).await;
            call.lost().unwrap();
            (
                serving,
                caller.open(&relay).await,
                S::PacketRecover { recovery },
            )
        } else {
            let call = caller.request(&relay, server.join()).await.unwrap();
            (
                call,
                server.open(&relay).await,
                S::PacketAccept {
                    join: reach(&mut wait).await,
                },
            )
        };
        relay
            .store
            .remove_account("fixture", "one", relay.clock.now())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            socket.request(request).await.err(),
            Some(Refusal::NotWaiting)
        );
        running.look_for_removals().await.unwrap();
        assert!(remaining.next().await.is_none());
        assert!(wait.next().await.is_none());
        assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
    }
}

#[tokio::test]
async fn restart_preserves_logins_but_no_wait_reservation_or_credential() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, mut serving, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    call.lost().unwrap();
    drop(relay);
    running.shutdown().await.unwrap();
    assert!(serving.next().await.is_none());
    assert!(wait.next().await.is_none());
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    assert_eq!(
        caller
            .request(&relay, S::PacketRecover { recovery })
            .await
            .err(),
        Some(Refusal::NotWaiting)
    );
    assert_eq!(
        caller.request(&relay, server.join()).await.err(),
        Some(Refusal::NotWaiting)
    );
    let mut wait = server.wait(&relay).await;
    connect(&relay, &caller, &server, &mut wait).await;
}

#[tokio::test]
async fn lost_owners_expire_even_without_another_request() {
    let dir = tempfile::tempdir().unwrap();
    let grace = Duration::from_millis(37);
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    let log = tempfile::tempfile().unwrap();
    let running = start_with(&dir, 1, 1, provider, |config| {
        config
            .with_connection_log(log.try_clone().unwrap())
            .with_packet_recovery_grace(grace)
    })
    .await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, mut serving, _) = connect(&relay, &caller, &server, &mut wait).await;
    tokio::time::pause();
    call.lost().unwrap();
    let start = Instant::now();
    tokio::time::advance(grace - Duration::from_millis(1)).await;
    assert!(serving.next().now_or_never().is_none());
    assert!(serving.next().await.is_none());
    assert!(start.elapsed() >= grace && start.elapsed() <= grace + Duration::from_millis(2));
    tokio::time::resume();
    drop(relay);
    let metrics = running.workload_metrics().unwrap();
    let status: serde_json::Value = serde_json::from_str(
        &crate::status(&dir.path().join("relay.db"), true)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status["traffic"]["completed"]["recovery_expired"], 1);
    running.shutdown().await.unwrap();
    use std::io::Seek;
    (&log).rewind().unwrap();
    let summary: serde_json::Value = serde_json::from_reader(log).unwrap();
    assert_eq!(summary["kind"], "packet");
    assert_eq!(summary["outcome"], "recovery_expired");
    assert_eq!(summary.as_object().unwrap().len(), 8);
    assert_eq!(
        summary["joining"],
        serde_json::json!({"bytes_sent":0,"carrier":"disconnected","carrier_changes":1})
    );
    assert_eq!(
        summary["serving"],
        serde_json::json!({"bytes_sent":0,"carrier":"websocket","carrier_changes":0})
    );
    assert_eq!(metrics.active_joins, 0);
}

#[tokio::test]
async fn a_cut_discards_undelivered_reaches_and_a_relogin_cannot_revive_them() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 2, 2).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let stale = caller.open(&relay).await;
    {
        let standing = relay.standing.lock().await;
        let fp = caller.signer.fingerprint();
        relay.store.forget_by_fingerprint(&fp).await.unwrap();
        relay.cut(
            &standing,
            &[fp.as_bytes().to_vec()],
            crate::standing::Cut::Refused,
        );
    }
    let caller = Device::login(&relay, 1, "one").await;
    assert_eq!(
        stale.request(server.join()).await.err(),
        Some(Refusal::LoginNeeded)
    );
    assert!(call.next().await.is_none());
    assert!(wait.next().now_or_never().is_none());
    connect(&relay, &caller, &server, &mut wait).await;
}

#[tokio::test]
async fn no_reach_until_the_wait_is_acknowledged_and_no_accept_after_wait_loss() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.request(&relay, S::PacketWait).await.unwrap();
    assert_eq!(
        caller.request(&relay, server.join()).await.err(),
        Some(Refusal::NotWaiting)
    );
    assert!(matches!(wait.next().await, Some(R::PacketWaiting)));
    wait.acknowledged().unwrap();
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    drop(wait);
    assert!(call.next().await.is_none());
    assert_eq!(
        server.request(&relay, S::PacketAccept { join }).await.err(),
        Some(Refusal::NotWaiting)
    );
}

#[tokio::test]
async fn wrong_routing_headers_cost_no_verification_and_full_workers_shed_packet_proofs() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let (_, hello) = Opening::start(&caller.signer, ADDRESS, true);
    assert_eq!(
        relay
            .packet_challenge(
                "192.0.2.1".parse().unwrap(),
                caller.account,
                Some(&"0".repeat(64)),
                &hello
            )
            .err(),
        Some(Refusal::Unexpected)
    );
    assert_eq!(
        running.workload_metrics().unwrap().verification.submitted,
        0
    );
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, held) = tokio::sync::oneshot::channel();
    let verifier = relay.verifier.clone();
    let busy = tokio::spawn(async move {
        verifier
            .run_bounded(Duration::from_millis(50), move || {
                started.send(()).unwrap();
                let _ = held.blocking_recv();
            })
            .await
            .unwrap()
    });
    ready.await.unwrap();
    let result = caller.prove(&relay, caller.account, Role::CallerOnly).await;
    release.send(()).unwrap();
    busy.await.unwrap();
    assert!(matches!(result, Err(Refusal::Unavailable)));
    assert_eq!(running.workload_metrics().unwrap().verification.shed, 1);
    caller.open(&relay).await;
}

#[tokio::test]
async fn an_unanswered_reach_expires_and_returns_every_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    tokio::time::pause();
    tokio::time::advance(relay.join_timeout).await;
    assert!(call.next().await.is_none());
    assert_eq!(running.workload_metrics().unwrap().joins_timed_out, 1);
    tokio::time::resume();
    assert_eq!(
        server.request(&relay, S::PacketAccept { join }).await.err(),
        Some(Refusal::NotWaiting)
    );
    connect(&relay, &caller, &server, &mut wait).await;
}

#[tokio::test]
async fn packet_join_distinguishes_caller_loss_from_unknown_and_unavailable_targets() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let target = Device::login(&relay, 2, "one").await;
    assert_eq!(
        caller.request(&relay, target.join()).await.err(),
        Some(Refusal::NotWaiting)
    );
    relay
        .store
        .forget_by_fingerprint(&target.signer.fingerprint())
        .await
        .unwrap();
    assert_eq!(
        caller.request(&relay, target.join()).await.err(),
        Some(Refusal::UnknownServer)
    );
    let socket = caller.open(&relay).await;
    relay
        .store
        .forget_by_fingerprint(&caller.signer.fingerprint())
        .await
        .unwrap();
    assert_eq!(
        socket.request(target.join()).await.err(),
        Some(Refusal::LoginNeeded)
    );
    assert_eq!(
        caller
            .prove(&relay, caller.account, Role::CallerOnly)
            .await
            .err(),
        Some(Refusal::LoginNeeded)
    );
}

#[tokio::test]
async fn undecided_standing_and_shutdown_are_retryable_before_and_after_proof() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    let running = start_with(&dir, 1, 1, provider.clone(), |config| config).await;
    let relay = running.relay.upgrade().unwrap();
    let device = Device::login(&relay, 1, "one").await;
    for stopping in [false, true] {
        let socket = device.open(&relay).await;
        if stopping {
            running.stopping.send_replace(true);
        } else {
            provider.set_admission_undecided(true);
            crate::admission::check_every_account(&relay, true)
                .await
                .unwrap();
        }
        assert_eq!(
            device
                .prove(&relay, device.account, Role::Serving)
                .await
                .err(),
            Some(Refusal::Unavailable)
        );
        assert_eq!(
            socket.request(S::PacketWait).await.err(),
            Some(Refusal::Unavailable)
        );
        if !stopping {
            provider.set_admission_undecided(false);
            crate::admission::check_every_account(&relay, true)
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn malformed_proofs_never_reach_the_verification_queue() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let device = Device::login(&relay, 1, "one").await;
    let (_, hello) = Opening::start(&device.signer, ADDRESS, true);
    let (min, max) = device.signer.identity().algorithm().signature_len_bounds();
    for (frame, expected) in [
        (S::PacketWait, Refusal::Unexpected),
        (
            S::Proof {
                signature: Bytes(vec![0; min - 1]),
            },
            Refusal::WrongProof,
        ),
        (
            S::Proof {
                signature: Bytes(vec![0; max + 1]),
            },
            Refusal::WrongProof,
        ),
    ] {
        let (challenge, _) = relay
            .packet_challenge(
                "192.0.2.1".parse().unwrap(),
                device.account,
                Some(&device.signer.fingerprint().to_hex()),
                &hello,
            )
            .unwrap();
        assert_eq!(
            challenge.prove(frame, Role::Serving).await.err(),
            Some(expected)
        );
        assert_eq!(
            running.workload_metrics().unwrap().verification.submitted,
            0
        );
    }
}

#[tokio::test]
async fn caller_only_cannot_accept_or_recover_a_serving_leg_even_with_the_right_identity() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    let phone = server
        .prove(&relay, server.account, Role::CallerOnly)
        .await
        .unwrap();
    assert_eq!(
        phone.request(S::PacketAccept { join }).await.err(),
        Some(Refusal::Unexpected)
    );
    let mut accepted = server
        .request(&relay, S::PacketAccept { join })
        .await
        .unwrap();
    joined(&mut call).await;
    let recovery = joined(&mut accepted).await;
    assert!(recovery.leg == Leg::Serving);
    accepted.lost().unwrap();
    let phone = server
        .prove(&relay, server.account, Role::CallerOnly)
        .await
        .unwrap();
    assert_eq!(
        phone.request(S::PacketRecover { recovery }).await.err(),
        Some(Refusal::Unexpected)
    );
    let mut owner = server
        .request(&relay, S::PacketRecover { recovery })
        .await
        .unwrap();
    assert!(matches!(
        owner.next().await,
        Some(R::PacketRecovered { .. })
    ));
}

#[tokio::test]
async fn slow_leg_drops_whole_packets_and_never_drains_after_cut() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, accepted, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    let left = call.owner(recovery);
    let right = accepted.owner(Recovery {
        leg: Leg::Serving,
        ..recovery
    });
    assert!(wait.owner(recovery).forward(&[1]).is_err());
    for len in [0, 1201] {
        assert!(left.forward(&vec![0; len]).is_err());
    }
    for _ in 0..32 {
        assert!(left.forward(&[7; 1200]).unwrap());
    }
    assert!(!left.forward(&[8]).unwrap());
    assert!(right.forward(&[9]).unwrap());
    assert_eq!(left.take(Duration::from_secs(1)).unwrap().unwrap().len(), 1);
    assert!(right.take(Duration::ZERO).unwrap().is_none());
    assert!(left.forward(&[3]).unwrap());
    relay.packets.cut_account(caller.account);
    assert!(right.take(Duration::from_secs(1)).is_err());
    assert!(left.forward(&[1]).is_err());
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
}

#[tokio::test]
async fn losing_a_leg_discards_both_backlogs_and_fences_the_old_writer() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, accepted, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    let left = call.owner(recovery);
    let right = accepted.owner(Recovery {
        leg: Leg::Serving,
        ..recovery
    });
    assert!(left.forward(&[1]).unwrap());
    assert!(right.forward(&[2]).unwrap());
    call.lost().unwrap();
    assert!(!right.forward(&[3]).unwrap());
    let mut replacement = caller
        .request(&relay, S::PacketRecover { recovery })
        .await
        .unwrap();
    let Some(R::PacketRecovered { recovery }) = replacement.next().await else {
        panic!("expected replacement")
    };
    let fresh = replacement.owner(recovery);
    assert!(left.forward(&[4]).is_err());
    assert!(left.take(Duration::MAX).is_err());
    assert!(right.take(Duration::MAX).unwrap().is_none());
    assert!(fresh.take(Duration::MAX).unwrap().is_none());
    assert!(fresh.forward(&[5]).unwrap());
    assert_eq!(right.take(Duration::MAX).unwrap().unwrap().as_ref(), &[5]);
    drop(accepted);
    assert!(fresh.forward(&[6]).is_err());
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
}

#[tokio::test]
async fn packet_accounting_survives_recovery_without_logging_the_credential() {
    let dir = tempfile::tempdir().unwrap();
    let log = tempfile::tempfile().unwrap();
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    let running = start_with(&dir, 1, 1, provider, |config| {
        config
            .with_connection_log(log.try_clone().unwrap())
            .with_connection_log_mode(crate::config::ConnectionLogMode::Identified)
    })
    .await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "fixture-user").await;
    let server = Device::login(&relay, 2, "fixture-user").await;
    let mut wait = server.wait(&relay).await;
    let (call, serving, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    serving
        .owner(Recovery {
            leg: Leg::Serving,
            ..recovery
        })
        .delivered(1200);
    call.lost().unwrap();
    let status = crate::status::snapshot(&relay, running.address());
    assert_eq!(status["packet_associations"], 1);
    assert_eq!(status["websocket_legs"]["joining"], 0);
    assert_eq!(status["websocket_legs"]["serving"], 1);
    assert_eq!(status["traffic"]["log_available"], 0);
    assert_eq!(status["traffic"]["joining_bytes"], 1200);
    assert!(!status.to_string().contains("fixture-user"));
    let replacement = caller
        .request(&relay, S::PacketRecover { recovery })
        .await
        .unwrap();
    serving
        .owner(Recovery {
            leg: Leg::Serving,
            ..recovery
        })
        .delivered(20);
    replacement.owner(recovery).delivered(37);
    assert_eq!(
        crate::status::snapshot(&relay, running.address())["recoveries"],
        1
    );
    drop(replacement);
    drop(relay);
    running.shutdown().await.unwrap();
    use std::io::Seek;
    (&log).rewind().unwrap();
    let summary: serde_json::Value = serde_json::from_reader(log).unwrap();
    assert_eq!(summary.as_object().unwrap().len(), 9);
    assert_eq!(summary["account"]["username"], "fixture-user");
    for (leg, count, changes) in [("joining", 1220, 2), ("serving", 37, 0)] {
        let party = &summary[leg];
        assert_eq!(party.as_object().unwrap().len(), 6);
        assert_eq!(party["address"], "192.0.2.1");
        assert_eq!(party["bytes_sent"], count);
        assert_eq!(party["carrier_changes"], changes);
        assert_eq!(party["carrier"], "websocket");
    }
}

#[tokio::test]
async fn shutdown_releases_both_lost_legs_even_while_a_handler_holds_the_relay() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, serving, _) = connect(&relay, &caller, &server, &mut wait).await;
    call.lost().unwrap();
    serving.lost().unwrap();
    assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
    let mut shutdown = std::pin::pin!(running.shutdown());
    assert!(shutdown.as_mut().now_or_never().is_none());
    assert_eq!(relay.workload.active_joins.load(Ordering::Relaxed), 0);
    assert!(matches!(wait.next().now_or_never(), Some(None)));
    drop(relay);
    shutdown.await.unwrap();
}

// Keep the runtime runnable across network, SQLite and proof worker calls.
// Only explicit advances should count against the deadline.
fn freeze_time() -> tokio::task::JoinHandle<()> {
    tokio::time::pause();
    tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    })
}

#[tokio::test]
async fn recovery_must_finish_before_the_deadline_even_if_proof_began_in_time() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    for ms in [14_999, 15_000, 15_001] {
        let (call, mut peer, recovery) = connect(&relay, &caller, &server, &mut wait).await;
        let clock = freeze_time();
        call.lost().unwrap();
        let fresh = caller.open(&relay).await;
        tokio::time::advance(Duration::from_millis(ms)).await;
        let result = fresh.request(S::PacketRecover { recovery }).await;
        if ms == 14_999 {
            let mut winner = result.unwrap();
            assert!(matches!(
                winner.next().await,
                Some(R::PacketRecovered { .. })
            ));
            tokio::time::advance(Duration::from_millis(2)).await;
            assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
            drop(winner);
        } else {
            assert_eq!(result.err(), Some(Refusal::NotWaiting));
        }
        assert!(matches!(peer.next().now_or_never(), Some(None)));
        assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
        clock.abort();
        tokio::time::resume();
    }
    // One place and one log line, both reusable after expiry.
    connect(&relay, &caller, &server, &mut wait).await;
}

#[tokio::test]
async fn two_lost_legs_recover_independently_and_only_one_claim_wins() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let mut serving = server
        .request(
            &relay,
            S::PacketAccept {
                join: reach(&mut wait).await,
            },
        )
        .await
        .unwrap();
    let left = joined(&mut call).await;
    let right = joined(&mut serving).await;
    call.lost().unwrap();
    let first = caller.open(&relay).await;
    serving.lost().unwrap();
    let second = caller.open(&relay).await;
    let claim = || S::PacketRecover { recovery: left };
    let attempts = tokio::join!(first.request(claim()), second.request(claim()));
    let mut winner = match attempts {
        (Ok(socket), Err(_)) | (Err(_), Ok(socket)) => socket,
        _ => panic!("expected one owner"),
    };
    let Some(R::PacketRecovered { recovery }) = winner.next().await else {
        panic!("missing replacement")
    };
    let owner = winner.owner(recovery);
    assert!(!owner.forward(&[1]).unwrap());
    let mut peer = server
        .request(&relay, S::PacketRecover { recovery: right })
        .await
        .unwrap();
    let Some(R::PacketRecovered { recovery }) = peer.next().await else {
        panic!("missing peer")
    };
    assert!(owner.forward(&[2]).unwrap());
    assert_eq!(
        peer.owner(recovery)
            .take(Duration::MAX)
            .unwrap()
            .unwrap()
            .as_ref(),
        &[2]
    );
    assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
    drop(peer);
    assert!(winner.next().await.is_none());
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
    connect(&relay, &caller, &server, &mut wait).await;
}

#[tokio::test]
async fn recovery_rechecks_login_freshness_at_commit() {
    use std::sync::atomic::AtomicBool;
    let dir = tempfile::tempdir().unwrap();
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    let expired = Arc::new(AtomicBool::new(false));
    let advance = Arc::new(AtomicBool::new(false));
    let clock = {
        let advance = advance.clone();
        crate::Clock::from_fn(move || {
            let at = std::time::UNIX_EPOCH + Duration::from_secs(1000);
            if expired.swap(advance.load(Ordering::Relaxed), Ordering::Relaxed) {
                at + Duration::from_secs(60)
            } else {
                at
            }
        })
    };
    let running = start_with(&dir, 1, 1, provider, |config| {
        config
            .with_clock(clock)
            .with_fresh_login_every(Duration::from_secs(60))
    })
    .await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, mut peer, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    call.lost().unwrap();
    let fresh = caller.open(&relay).await;
    // The snapshot starts while logged in. The next reading is at expiry.
    advance.store(true, Ordering::Relaxed);
    assert_eq!(
        fresh.request(S::PacketRecover { recovery }).await.err(),
        Some(Refusal::NotWaiting)
    );
    assert!(matches!(peer.next().now_or_never(), Some(None)));
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
}

#[tokio::test]
async fn surviving_socket_finishes_its_current_write_and_carries_the_replacement() {
    use axum::extract::ws::Message;
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let mut serving = server
        .request(
            &relay,
            S::PacketAccept {
                join: reach(&mut wait).await,
            },
        )
        .await
        .unwrap();
    let recovery = joined(&mut call).await;
    let peer = joined(&mut serving).await;
    let old = call.owner(recovery);

    // Hold the sink inside its first write while the other socket drops.
    let (writes, mut frames) = mpsc::channel(1);
    let (resume, blocked) = tokio::sync::oneshot::channel();
    let sink = futures_util::sink::unfold(
        (writes, Some(blocked)),
        |(writes, blocked), frame| async move {
            writes.send(frame).await.unwrap();
            if let Some(blocked) = blocked {
                blocked.await.unwrap();
            }
            Ok((writes, None))
        },
    );
    let mut pump = std::pin::pin!(pump::joined(
        (Box::pin(sink), futures_util::stream::pending()),
        serving,
        peer,
        &relay,
        pump::Timings::default()
    ));
    assert!(old.forward(&[1]).unwrap());
    assert!(pump.as_mut().now_or_never().is_none());
    assert!(matches!(frames.try_recv(), Ok(Message::Binary(b)) if b.as_ref()==[1]));
    assert!(old.forward(&[2]).unwrap());
    call.lost().unwrap();
    assert!(pump.as_mut().now_or_never().is_none());
    let mut fresh = caller
        .request(&relay, S::PacketRecover { recovery })
        .await
        .unwrap();
    let Some(R::PacketRecovered { recovery }) = fresh.next().await else {
        panic!("expected replacement")
    };
    assert!(fresh.owner(recovery).forward(&[3]).unwrap());
    resume.send(()).unwrap();
    tokio::select! {
        _ = &mut pump => panic!("surviving pump exited"),
        frame = frames.recv() => assert!(matches!(frame, Some(Message::Binary(b)) if b.as_ref()==[3])),
    }
}

#[tokio::test]
async fn same_identity_under_another_account_cannot_claim_a_lost_leg() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, _peer, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    call.lost().unwrap();
    let moved = Device::login(&relay, 1, "two").await;
    assert!(moved.signer.fingerprint() == caller.signer.fingerprint());
    assert_ne!(moved.account, caller.account);
    assert_eq!(
        moved
            .request(&relay, S::PacketRecover { recovery })
            .await
            .err(),
        Some(Refusal::NotWaiting)
    );
}

#[tokio::test]
async fn revocation_cuts_a_lost_leg_immediately_even_if_the_identity_logs_in_again() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, mut peer, recovery) = connect(&relay, &caller, &server, &mut wait).await;
    call.lost().unwrap();
    assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
    crate::admission::refuse(&relay, &relay.checks.begin("fixture", "one"))
        .await
        .unwrap();
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
    assert!(matches!(peer.next().now_or_never(), Some(None)));
    assert!(matches!(wait.next().now_or_never(), Some(None)));
    assert!(
        caller
            .prove(&relay, caller.account, Role::Serving)
            .await
            .is_err()
    );
    let caller = Device::login(&relay, 1, "one").await;
    assert_eq!(
        caller
            .request(&relay, S::PacketRecover { recovery })
            .await
            .err(),
        Some(Refusal::NotWaiting)
    );
    let mut wait = server.wait(&relay).await;
    connect(&relay, &caller, &server, &mut wait).await;
}

enum EndOfGrant {
    Standby,
    ReplaceListener,
    Status,
    Rotate,
    Cut,
    Loss,
    Lapse,
}

#[tokio::test]
async fn udp_standby_echoes_leave_only_an_anonymous_summary() {
    exercise_listener("127.0.0.1:0", EndOfGrant::Standby).await;
}

#[tokio::test]
async fn udp_listener_replacement_withdraws_old_namespace_on_the_control_timer() {
    exercise_listener("127.0.0.1:0", EndOfGrant::ReplaceListener).await;
}

#[tokio::test]
async fn udp_status_counts_only_observed_ingress_in_json_and_text() {
    exercise_listener("127.0.0.1:0", EndOfGrant::Status).await;
}

#[tokio::test]
async fn udp_listener_rotates_on_the_packet_that_reaches_the_failure_margin() {
    exercise_listener("127.0.0.1:0", EndOfGrant::Rotate).await;
}

#[tokio::test]
async fn udp_listener_replies_only_from_the_configured_port_until_cut() {
    exercise_listener("127.0.0.1:0", EndOfGrant::Cut).await;
}

#[tokio::test]
async fn udp_listener_recovery_fences_old_generation_and_resumes_framed() {
    exercise_listener("127.0.0.1:0", EndOfGrant::Loss).await;
}

#[tokio::test]
async fn udp_listener_shard_misdirection_and_revocation_leave_other_account_live() {
    exercise_listener("127.0.0.1:0", EndOfGrant::Lapse).await;
}

#[tokio::test]
async fn udp_listener_reflects_ipv6_when_available() {
    if std::net::UdpSocket::bind("[::1]:0").is_ok() {
        exercise_listener("[::1]:0", EndOfGrant::Cut).await;
    }
}

async fn exercise_listener(bind: &str, end: EndOfGrant) {
    use tokio::{net::UdpSocket, time::timeout};
    let mut diagnostics = tempfile::tempfile().unwrap();
    let _logging = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_env_filter("shaman_relay=trace")
            .with_writer(std::sync::Mutex::new(diagnostics.try_clone().unwrap()))
            .finish(),
    );
    tracing::trace!("capturing relay diagnostics");
    let dir = tempfile::tempdir().unwrap();
    let log = tempfile::tempfile().unwrap();
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
    let running = start_with(&dir, 1, 2, provider, |config| {
        config.with_connection_log(log.try_clone().unwrap())
    })
    .await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (proven, mut endpoint) = caller
        .prove_both(&relay, caller.account, Role::Serving)
        .await
        .unwrap();
    endpoint.server(&server.join()).unwrap();
    let mut call = proven.request(server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    let mut serving = server
        .request(&relay, S::PacketAccept { join })
        .await
        .unwrap();
    let serving_recovery = joined(&mut serving).await;
    let peer = serving.owner(serving_recovery);
    let recovery = joined(&mut call).await;
    endpoint.relay(&R::PacketJoined { recovery }).unwrap();
    let socket = UdpSocket::bind(bind).await.unwrap();
    let addr = socket.local_addr().unwrap();
    let mut listener = udp::Listener::new(socket);
    let _gateway = listener.install(
        &relay,
        crate::validate_udp("https://relay.example.com", &addr.to_string()).unwrap(),
    );
    let client = UdpSocket::bind(bind).await.unwrap();
    let now = relay
        .clock
        .now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut private = vec![
        client.local_addr().unwrap().to_string(),
        caller.signer.fingerprint().to_hex(),
        server.signer.fingerprint().to_hex(),
        "192.0.2.5:4001".to_owned(),
        "synthetic candidate".to_owned(),
        "survivor".to_owned(),
        "udp.example".to_owned(),
    ];
    endpoint.stage_udp(true).unwrap();
    let formats = endpoint.formats();
    let offer = S::Offer {
        formats: formats.clone(),
    };
    endpoint.server(&offer).unwrap();
    {
        let mut state = relay.packets.0.lock().unwrap();
        let owner = &mut state
            .accounts
            .get_mut(&caller.account)
            .unwrap()
            .associations
            .get_mut(&recovery.association.0)
            .unwrap()
            .caller
            .control;
        owner.stage_udp(true).unwrap();
        owner.server(&offer).unwrap();
        let selected = owner.selection(&formats);
        owner.relay(&selected).unwrap();
        endpoint.relay(&selected).unwrap();
        let grant = listener
            .routes
            .issue(
                owner,
                caller.account,
                "udp.example",
                addr.port().try_into().unwrap(),
                now,
            )
            .unwrap();
        endpoint.relay(&grant).unwrap();
        let R::Credentials { grant } = grant else {
            panic!()
        };
        for token in [
            serde_json::to_value(grant.route).unwrap(),
            serde_json::to_value(grant.to_relay).unwrap(),
            serde_json::to_value(grant.to_endpoint).unwrap(),
            serde_json::to_value(recovery.credential).unwrap(),
            serde_json::to_value(recovery.association).unwrap(),
        ] {
            private.push(token.as_str().unwrap().to_owned());
        }
    }
    let request = endpoint.begin_echo(addr, 1, now, <[u8]>::to_vec).unwrap();
    let silent = async |listener: &mut udp::Listener, wire: &[u8]| {
        client.send_to(wire, addr).await.unwrap();
        timeout(Duration::from_secs(2), listener.receive(&relay))
            .await
            .unwrap()
            .unwrap();
        let mut buf = [0; 128];
        assert!(
            timeout(Duration::from_millis(20), client.recv_from(&mut buf))
                .await
                .is_err()
        );
    };
    let mut unknown = request.clone();
    unknown[0] = 0x1f;
    let mut wrong_route = request.clone();
    wrong_route[1] ^= 1;
    let mut forged = request.clone();
    forged[71] ^= 1;
    for wire in [&request[..71], &unknown, &wrong_route, &forged, &[0; 1500]] {
        silent(&mut listener, wire).await;
    }
    // The damaged copies must neither elicit a challenge nor spend the
    // authentic request's sequence.
    let mut buf = [0; 1232];
    let mut outgoing = request.clone();
    let wrong = UdpSocket::bind(bind).await.unwrap();
    for step in 0..4 {
        client.send_to(&outgoing, addr).await.unwrap();
        timeout(Duration::from_secs(2), listener.receive(&relay))
            .await
            .unwrap()
            .unwrap();
        let (n, from) = timeout(Duration::from_secs(2), client.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(from, addr);
        assert!(n <= outgoing.len());
        let result =
            endpoint.receive_echo(from, 1, &buf[..n], now, |proof| outgoing = proof.to_vec());
        assert_eq!(
            result,
            (step % 2 == 1).then(|| client.local_addr().unwrap())
        );
        if step == 1 {
            let pending = endpoint.queue_udp(&[7; 1200], now).unwrap();
            let wire = endpoint.send_udp(pending, now, <[u8]>::to_vec).unwrap();
            client.send_to(&wire, addr).await.unwrap();
            listener.receive(&relay).await.unwrap();
            assert!(peer.take(Duration::MAX).unwrap().is_none());
            outgoing = endpoint
                .begin_size_check(addr, 1, now, <[u8]>::to_vec)
                .unwrap();
        }
    }
    // Wrong tuple cannot spend the packet. Exact queue capacity applies
    // to both ingress carriers and neither framing nor echo reaches QUIC.
    assert_eq!(relay.packets.status().last_udp, [0, 0]);
    let check_private = |evidence: &str| {
        for value in &private {
            assert!(
                !evidence.contains(value),
                "private packet detail in operator output"
            );
        }
    };
    let check_status = || {
        let status = crate::status::snapshot(&relay, running.address());
        check_private(&status.to_string());
        assert!(status["udp"].get("standby").is_none());
    };
    check_status();
    if !matches!(end, EndOfGrant::Standby) {
        let payload = b"synthetic candidate 192.0.2.5:4001";
        let pending = endpoint.queue_udp(payload, now).unwrap();
        let wire = endpoint.send_udp(pending, now, <[u8]>::to_vec).unwrap();
        client.send_to(&wire, addr).await.unwrap();
        listener.receive(&relay).await.unwrap();
        assert_eq!(peer.take(Duration::MAX).unwrap().unwrap().as_ref(), payload);
        for i in 0..33 {
            let pending = endpoint.queue_udp(&[i; 1200], now).unwrap();
            let wire = endpoint.send_udp(pending, now, <[u8]>::to_vec).unwrap();
            if i == 0 {
                wrong.send_to(&wire, addr).await.unwrap();
                listener.receive(&relay).await.unwrap();
                assert!(peer.take(Duration::MAX).unwrap().is_none());
            }
            client.send_to(&wire, addr).await.unwrap();
            listener.receive(&relay).await.unwrap();
        }
        assert_eq!(relay.packets.status().last_udp, [1, 0]);
        for i in 0..32 {
            assert_eq!(
                peer.take(Duration::MAX).unwrap().unwrap().as_ref(),
                &[i; 1200]
            );
        }
        assert!(peer.take(Duration::MAX).unwrap().is_none());
        check_status();
    }
    silent(&mut listener, &request).await;
    let fresh = endpoint.begin_echo(addr, 1, now, <[u8]>::to_vec).unwrap();
    assert!(listener.routes.lookup(&fresh).is_some());
    match end {
        EndOfGrant::Status => {
            let db = dir.path().join("relay.db");
            let status: serde_json::Value =
                serde_json::from_str(&crate::status(&db, true).await.unwrap()).unwrap();
            assert_eq!(
                status["udp"],
                serde_json::json!({
                    "endpoint":addr,
                    "advertised":addr,
                    "validation":"per_leg",
                    "fallback":"websocket",
                    "last_data_from":{"joining":1,"serving":0}
                })
            );
            assert_eq!(
                status["websocket_legs"],
                serde_json::json!({"joining":1,"serving":1})
            );
            let text = crate::status(&db, false).await.unwrap();
            assert!(text.contains(&format!(
                "UDP at {addr}, last data received over UDP from 1 joining, 0 serving"
            )));
            let pressure = relay.standing.lock().await;
            silent(&mut listener, &fresh).await;
            drop(pressure);
            assert_eq!(
                crate::status::snapshot(&relay, running.address())["pressure"]["udp_datagrams_shed"],
                1
            );
            relay.packets.cut_account(caller.account);
        }
        EndOfGrant::ReplaceListener => {
            use axum::extract::ws::Message;
            use shaman_relay_protocol::v3::Frame;
            let socket = UdpSocket::bind(bind).await.unwrap();
            let next = socket.local_addr().unwrap();
            let replacement = udp::Listener::new(socket);
            let _installed = replacement.install(
                &relay,
                crate::validate_udp("https://relay.example.com", &next.to_string()).unwrap(),
            );
            // The old listener still exists, but can no longer answer or send.
            silent(&mut listener, &fresh).await;
            assert!(peer.websocket(b"survivor", &relay).unwrap());
            assert_eq!(
                call.owner(recovery)
                    .take(Duration::MAX)
                    .unwrap()
                    .unwrap()
                    .as_ref(),
                b"survivor"
            );
            let (tx, mut rx) = mpsc::channel(1);
            let sink = futures_util::sink::unfold(tx, |tx, frame| async move {
                tx.send(frame).await.unwrap();
                Ok(tx)
            });
            let pump = pump::joined(
                (Box::pin(sink), futures_util::stream::pending()),
                call,
                recovery,
                &relay,
                pump::Timings {
                    udp_maintenance: Duration::from_millis(5),
                    ..Default::default()
                },
            );
            tokio::pin!(pump);
            tokio::select! {
                _ = &mut pump => panic!("listener replacement closed the association"),
                frame = timeout(Duration::from_secs(2), rx.recv()) => {
                    let Some(Message::Text(text)) = frame.unwrap() else {
                        panic!("expected withdrawal")
                    };
                    assert!(matches!(R::decode(&text), Ok(R::Withdraw { format: 1 })));
                    assert!(listener.routes.lookup(&fresh).is_none());
                }
            }
        }
        EndOfGrant::Rotate => {
            // No control timer runs here. One bad tag already arrived
            // before validation. A known route reaches the cipher.
            let pending = endpoint.queue_udp(b"old key", now).unwrap();
            let stale = endpoint.send_udp(pending, now, <[u8]>::to_vec).unwrap();
            let mut damaged = fresh.clone();
            *damaged.last_mut().unwrap() ^= 1;
            timeout(Duration::from_secs(5), async {
                for _ in 1..2047 {
                    client.send_to(&damaged, addr).await.unwrap();
                    listener.receive(&relay).await.unwrap();
                }
                assert!(listener.routes.lookup(&fresh).is_some());
                client.send_to(&damaged, addr).await.unwrap();
                listener.receive(&relay).await.unwrap();
            })
            .await
            .unwrap();
            assert!(listener.routes.lookup(&fresh).is_none());
            let reply = call.next().await.unwrap();
            assert!(matches!(&reply, R::Credentials { grant } if grant.serial.get() == 2));
            endpoint.relay(&reply).unwrap();
            assert_eq!(endpoint.data_path(now), None);
            let mut next = endpoint
                .begin_size_check(addr, 1, now, <[u8]>::to_vec)
                .unwrap();
            assert!(listener.routes.lookup(&next).is_some());
            timeout(Duration::from_secs(2), async {
                for _ in 0..2 {
                    client.send_to(&next, addr).await.unwrap();
                    listener.receive(&relay).await.unwrap();
                    let (n, source) = client.recv_from(&mut buf).await.unwrap();
                    endpoint.receive_echo(source, 1, &buf[..n], now, |proof| next = proof.to_vec());
                }
                assert_eq!(endpoint.data_path(now), Some(addr));
                let pending = endpoint.queue_udp(b"new key", now).unwrap();
                let current = endpoint.send_udp(pending, now, <[u8]>::to_vec).unwrap();
                for packet in [stale, current] {
                    client.send_to(&packet, addr).await.unwrap();
                    listener.receive(&relay).await.unwrap();
                }
                assert_eq!(
                    peer.take(Duration::MAX).unwrap().unwrap().as_ref(),
                    b"new key"
                );
                assert!(peer.take(Duration::MAX).unwrap().is_none());
            })
            .await
            .unwrap();
        }
        EndOfGrant::Standby | EndOfGrant::Cut => relay.packets.cut_account(caller.account),
        EndOfGrant::Loss => {
            let old = call.owner(recovery);
            let pending = endpoint.queue_udp(b"stale", now).unwrap();
            let wire = endpoint.send_udp(pending, now, <[u8]>::to_vec).unwrap();
            call.lost().unwrap();
            check_status();
            let mut recovered = caller
                .request(&relay, S::PacketRecover { recovery })
                .await
                .unwrap();
            let Some(R::PacketRecovered { recovery: new }) = recovered.next().await else {
                panic!("expected recovery")
            };
            assert!(
                new.association == recovery.association
                    && new.generation.get() == recovery.generation.get() + 1
            );
            assert!(old.forward(b"stale").is_err());
            client.send_to(&wire, addr).await.unwrap();
            listener.receive(&relay).await.unwrap();
            assert!(peer.take(Duration::MAX).unwrap().is_none());
            let owner = recovered.owner(new);
            assert!(peer.websocket(b"fresh", &relay).unwrap());
            assert_eq!(
                owner.take(Duration::MAX).unwrap().unwrap().as_ref(),
                b"fresh"
            );
            assert_eq!(relay.packets.status().last_udp, [0, 0]);
            assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
        }
        EndOfGrant::Lapse => {
            let other = Device::login(&relay, 3, "two").await;
            let target = Device::login(&relay, 4, "two").await;
            let mut waiting = target.wait(&relay).await;
            let (sibling, remote, claim) = connect(&relay, &other, &target, &mut waiting).await;
            let receiver = remote.owner(Recovery {
                leg: Leg::Serving,
                ..claim
            });
            assert_ne!(other.account, caller.account);
            // Misdirect a real echo to the second account's live route.
            // That shard must check its own keys before answering.
            let mut misdirected = fresh.clone();
            {
                let mut locked = relay.packets.0.lock().unwrap();
                let control = &mut locked
                    .accounts
                    .get_mut(&other.account)
                    .unwrap()
                    .associations
                    .get_mut(&claim.association.0)
                    .unwrap()
                    .caller
                    .control;
                control.stage_udp(true).unwrap();
                control.server(&offer).unwrap();
                control.relay(&control.selection(&formats)).unwrap();
                let R::Credentials { grant } = listener
                    .routes
                    .issue(
                        control,
                        other.account,
                        "udp.example",
                        addr.port().try_into().unwrap(),
                        now,
                    )
                    .unwrap()
                else {
                    unreachable!()
                };
                misdirected[1..12].copy_from_slice(&grant.route.0);
            }
            assert_eq!(
                listener.routes.lookup(&misdirected).unwrap().account,
                other.account
            );
            silent(&mut listener, &misdirected).await;
            crate::admission::refuse(&relay, &relay.checks.begin("fixture", "one"))
                .await
                .unwrap();
            assert_eq!(running.workload_metrics().unwrap().active_joins, 1);
            assert!(peer.take(Duration::MAX).is_err());
            assert!(listener.routes.lookup(&misdirected).is_some());
            assert!(
                sibling
                    .owner(claim)
                    .websocket(b"other account", &relay)
                    .unwrap()
            );
            assert_eq!(
                receiver.take(Duration::MAX).unwrap().unwrap().as_ref(),
                b"other account"
            );
        }
    }
    assert!(listener.routes.lookup(&fresh).is_none());
    silent(&mut listener, &fresh).await;
    if matches!(
        end,
        EndOfGrant::Status | EndOfGrant::Loss | EndOfGrant::ReplaceListener | EndOfGrant::Standby
    ) {
        use std::io::{Read, Seek};
        check_status();
        relay.packets.cut_account(caller.account);
        drop(relay);
        running.shutdown().await.unwrap();
        (&log).rewind().unwrap();
        let summary: serde_json::Value = serde_json::from_reader(log).unwrap();
        check_private(&summary.to_string());
        diagnostics.rewind().unwrap();
        let mut text = String::new();
        diagnostics.read_to_string(&mut text).unwrap();
        assert!(text.contains("capturing relay diagnostics"));
        check_private(&text);
        assert_eq!(summary.as_object().unwrap().len(), 8);
        assert!(summary.get("account").is_none());
        for side in ["joining", "serving"] {
            let leg = &summary[side];
            assert_eq!(leg.as_object().unwrap().len(), 3);
            assert!(leg["bytes_sent"].is_number());
            assert!(leg["carrier_changes"].is_number());
            assert!(leg["carrier"].is_string());
        }
        assert!(!summary.to_string().contains(&addr.ip().to_string()));
        match end {
            EndOfGrant::Status => {
                assert_eq!(summary["joining"]["carrier"], "udp");
                assert_eq!(summary["joining"]["carrier_changes"], 1);
            }
            EndOfGrant::Loss => {
                assert_eq!(summary["joining"]["carrier"], "websocket");
                assert_eq!(summary["joining"]["carrier_changes"], 3);
            }
            EndOfGrant::Standby => {
                assert_eq!(summary["joining"]["carrier_changes"], 0);
                assert_eq!(summary["joining"]["bytes_sent"], 0);
            }
            EndOfGrant::ReplaceListener => {
                assert!(summary["joining"]["carrier_changes"].as_u64().unwrap() >= 1)
            }
            _ => unreachable!(),
        }
    }
}
