use super::*;
use crate::{
    Admission, AdmissionRule, Identity, RelayConfig, RunningRelay, ScriptedProvider, start,
};
use futures_util::FutureExt;
use shaman_identity::{IdentityKind, IdentitySigner, SignContext, testing::deterministic_signer};
use shaman_relay_protocol::v3::Opening;
use std::num::NonZeroU32;

const ADDRESS: &str = "https://relay.example";

async fn run(dir: &tempfile::TempDir, cap: u32, lines: usize) -> RunningRelay {
    let provider = Arc::new(ScriptedProvider::new().standing_in_for("fixture"));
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
    start(config, provider).await.unwrap()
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
        let (opening, hello) = Opening::start(&self.signer, ADDRESS, true);
        let (challenge, reply) =
            relay.packet_challenge(hint, Some(&self.signer.fingerprint().to_hex()), &hello)?;
        let (pending, proof) = opening.answer(&reply, &SignContext::local()).await.unwrap();
        let (socket, reply) = challenge.prove(proof, role).await?;
        assert!(pending.finish(&reply).unwrap().packets());
        Ok(socket)
    }
    async fn open<'a>(&self, relay: &'a Relay) -> Proven<'a> {
        self.prove(relay, self.account, Role::Serving)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_hint_never_grants_standing_and_a_phone_cannot_wait() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let phone = Device::login(&relay, 1, "one").await;
    let other = Device::login(&relay, 2, "two").await;
    assert!(
        phone
            .prove(&relay, other.account, Role::CallerOnly)
            .await
            .is_err()
    );
    let socket = phone
        .prove(&relay, phone.account, Role::CallerOnly)
        .await
        .unwrap();
    assert!(socket.request(S::PacketWait).await.is_err());
    let mut wait = other.request(&relay, S::PacketWait).await.unwrap();
    assert!(matches!(wait.next().await, Some(R::PacketWaiting)));
    wait.acknowledged().unwrap();
    assert!(phone.request(&relay, other.join()).await.is_err());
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
    assert!(
        caller
            .request(&relay, S::PacketAccept { join })
            .await
            .is_err()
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
    assert!(caller.request(&relay, server.join()).await.is_err());
    call.lost().unwrap();
    assert!(caller.request(&relay, server.join()).await.is_err());
    assert!(
        server
            .request(&relay, S::PacketRecover { recovery })
            .await
            .is_err()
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
    assert!(
        caller
            .request(&relay, S::PacketRecover { recovery })
            .await
            .is_err()
    );
    relay
        .packets
        .stop_serving(server.account, server.signer.fingerprint());
    assert!(serving.next().await.is_none());
    assert!(wait.next().await.is_none());
    assert!(
        caller
            .request(&relay, S::PacketRecover { recovery: new })
            .await
            .is_err()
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
        assert!(caller.request(&relay, server.join()).await.is_err());
        assert!(wait.next().now_or_never().is_none());
        drop(call);
        assert!(
            server
                .request(&relay, S::PacketAccept { join })
                .await
                .is_err()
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
    assert!(caller.request(&relay, server.join()).await.is_err());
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
    assert!(
        target
            .request(&relay, S::PacketAccept { join })
            .await
            .is_err()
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
        assert!(socket.request(request).await.is_err());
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
    assert!(
        caller
            .request(&relay, S::PacketRecover { recovery })
            .await
            .is_err()
    );
    assert!(caller.request(&relay, server.join()).await.is_err());
    let mut wait = server.wait(&relay).await;
    connect(&relay, &caller, &server, &mut wait).await;
}

#[tokio::test]
async fn lost_owners_expire_even_without_another_request() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let server = Device::login(&relay, 2, "one").await;
    let mut wait = server.wait(&relay).await;
    let (call, mut serving, _) = connect(&relay, &caller, &server, &mut wait).await;
    tokio::time::pause();
    call.lost().unwrap();
    tokio::time::advance(Duration::from_secs(15)).await;
    assert!(serving.next().await.is_none());
    assert_eq!(running.workload_metrics().unwrap().active_joins, 0);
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
    assert!(stale.request(server.join()).await.is_err());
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
    assert!(caller.request(&relay, server.join()).await.is_err());
    assert!(matches!(wait.next().await, Some(R::PacketWaiting)));
    wait.acknowledged().unwrap();
    let mut call = caller.request(&relay, server.join()).await.unwrap();
    let join = reach(&mut wait).await;
    drop(wait);
    assert!(call.next().await.is_none());
    assert!(
        server
            .request(&relay, S::PacketAccept { join })
            .await
            .is_err()
    );
}

#[tokio::test]
async fn wrong_routing_headers_cost_no_verification_and_full_workers_shed_packet_proofs() {
    let dir = tempfile::tempdir().unwrap();
    let running = run(&dir, 1, 1).await;
    let relay = running.relay.upgrade().unwrap();
    let caller = Device::login(&relay, 1, "one").await;
    let (_, hello) = Opening::start(&caller.signer, ADDRESS, true);
    assert!(
        relay
            .packet_challenge(caller.account, Some(&"0".repeat(64)), &hello)
            .is_err()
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
    assert!(
        server
            .request(&relay, S::PacketAccept { join })
            .await
            .is_err()
    );
    connect(&relay, &caller, &server, &mut wait).await;
}
