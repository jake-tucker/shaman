// Throwaway experiment. Can the two rustls adapters start Shaman mTLS
// with an independent Initial cipher, and what happens on a cold path?
use shaman_identity::{
    CanonicalIdentity, IdentityKind::*, IdentitySigner, testing::deterministic_signer,
};
use shaman_pairing::{invite_v2::InviteToken, pq::*};
use std::sync::Arc;

#[derive(Debug)]
struct Expected(CanonicalIdentity, Option<InviteToken>);
impl ClientEligibility for Expected {
    fn is_eligible(&self, id: &CanonicalIdentity, t: Option<&InviteToken>) -> bool {
        id == &self.0 && t == self.1.as_ref()
    }
}
fn initial() -> rustls::quic::Suite {
    rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .unwrap()
        .quic_suite()
        .unwrap()
}
fn policy(c: &PqClientTls, s: &PqServerTls) {
    use rustls::CipherSuite::*;
    for provider in [c.config.crypto_provider(), s.config.crypto_provider()] {
        assert_eq!(
            provider
                .kx_groups
                .iter()
                .map(|g| g.name())
                .collect::<Vec<_>>(),
            [rustls::NamedGroup::X25519MLKEM768]
        );
        assert!(provider.cipher_suites.iter().all(|cs| matches!(
            cs.suite(),
            TLS13_AES_256_GCM_SHA384 | TLS13_CHACHA20_POLY1305_SHA256
        )));
    }
    assert!(!c.config.enable_early_data);
    assert_eq!(s.config.max_early_data_size, 0);
    assert_eq!(s.config.send_tls13_tickets, 0);
    assert!(!s.config.ticketer.enabled() && !s.config.session_storage.can_cache());
}
fn pair(c: &IdentitySigner, s: &IdentitySigner, alpn: &[u8]) -> (PqClientTls, PqServerTls) {
    let client = pq_client_config(s.fingerprint(), c, None, vec![alpn.to_vec()]).unwrap();
    let server = pq_server_config(
        s,
        Arc::new(Expected(c.identity().clone(), None)),
        vec![alpn.to_vec()],
        false,
    )
    .unwrap();
    policy(&client, &server);
    (client, server)
}
macro_rules! baseline {
    ($p:ident,$c:expr,$s:expr) => {{
        use $p::{
            Side,
            crypto::{
                ClientConfig as _, ServerConfig as _,
                rustls::{QuicClientConfig, QuicServerConfig},
            },
            transport_parameters::TransportParameters,
        };
        let p = TransportParameters::read(Side::Client, &mut &[][..]).unwrap();
        let client =
            Arc::new(QuicClientConfig::with_initial($c.config.clone(), initial()).unwrap());
        let server =
            Arc::new(QuicServerConfig::with_initial($s.config.clone(), initial()).unwrap());
        println!("{} wrappers ok", stringify!($p));
        for side in ["client", "server"] {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if side == "client" {
                    drop(client.clone().start_session(1, "test.invalid", &p).unwrap());
                } else {
                    drop(server.clone().start_session(1, &p));
                }
            }));
            let e = r.err().expect("baseline changed");
            let message = e.downcast_ref::<String>().unwrap();
            println!("{} {side} caught {message}", stringify!($p));
            assert!(message.contains("TLS13_AES_128_GCM_SHA256 is required"));
        }
    }};
}
fn baseline() {
    let outer = shaman_tls::pq_relay_https_provider();
    let client = rustls::ClientConfig::builder_with_provider(outer.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    let server = rustls::ServerConfig::builder_with_provider(outer)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(rustls::server::ResolvesServerCertUsingSni::new()));
    println!(
        "outer config only {:?} {:?}",
        client.check_quic().err().unwrap(),
        server.quic_initial_suite().err().unwrap()
    );

    let (c, s) = pair(
        &deterministic_signer(HardwareMlDsa87, [1; 32]),
        &deterministic_signer(SoftwareMlDsa87, [2; 32]),
        b"h3",
    );
    println!(
        "rustls client {:?} server {:?}",
        c.config.check_quic().err(),
        s.config.quic_initial_suite().err()
    );
    baseline!(quinn_proto, c, s);
    baseline!(noq_proto, c, s);
}
use shaman_identity::{
    AttemptGuard, CallbackSigner, DEFAULT_SIGN_TIMEOUT, FakeSigningClock, HardwareSigningJob,
    JobFailure, ScheduledSigner, SignContext, SigningClock,
};
use std::{
    net::SocketAddr,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    time::{sleep, timeout},
};
const LOCAL: &str = "127.0.0.1:0";
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn checked_leaf(
    any: Box<dyn std::any::Any>,
    role: LeafRole,
    expected: &IdentitySigner,
    token: Option<&InviteToken>,
) {
    let certs = any
        .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .unwrap();
    assert_eq!(certs.len(), 1);
    let parsed = parse_unsigned_leaf(&certs[0], &[], role).unwrap();
    assert_eq!(&parsed.identity, expected.identity());
    parsed.identity.check_pin(&expected.fingerprint()).unwrap();
    assert_eq!(parsed.enrollment_token.as_ref(), token);
}
fn instrument(key: IdentitySigner, corrupt: bool, calls: Arc<AtomicUsize>) -> IdentitySigner {
    IdentitySigner::new(CallbackSigner::new(key.identity().clone(), move |msg| {
        calls.fetch_add(1, SeqCst);
        let mut sig = key.sign(msg)?;
        if corrupt {
            sig[0] ^= 1;
        }
        Ok(sig)
    }))
}

// A single loopback UDP hop. Hold the order within a burst.
async fn pump(socket: UdpSocket, server: SocketAddr, start: Instant, case: String) {
    use tokio::time::{Instant as Clock, sleep_until};
    let mut client = None;
    let mut buf = [0; 65536];
    let mut pending = std::collections::VecDeque::<(Clock, SocketAddr, Vec<u8>)>::new();
    let mut from_server = 0;
    loop {
        let next = pending
            .front()
            .map(|p| p.0)
            .unwrap_or_else(|| Clock::now() + ms(2000));
        tokio::select! {
         r=socket.recv_from(&mut buf)=>{
           let (n,src)=r.unwrap();
           assert!(n<=1200);
           let (side,to)=if src==server {from_server+=1; ("S",client.unwrap())}else{client=Some(src);("C",server)};
           let lost=case=="blocked" || (case=="loss" && side=="S" && from_server==3);
           println!("udp {side} {n} {} {}",start.elapsed().as_micros(),if lost{"drop"}else{"forward"});
           if !lost {pending.push_back((Clock::now()+ms(10),to,buf[..n].to_vec()));}
         }
         _=sleep_until(next), if !pending.is_empty()=>{
            let (_,to,data)=pending.pop_front().unwrap();
            socket.send_to(&data,to).await.unwrap();
         }
        }
    }
}

async fn tcp(c: &IdentitySigner, s: &IdentitySigner, admission: &ServingHandshakeAdmission) {
    let listener = TcpListener::bind(LOCAL).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (client, server) = pair(c, s, b"h2");
    let client = async {
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut tls = pq_tls_connect_with_context(
            &tokio_rustls::TlsConnector::from(client.config),
            "test.invalid".try_into().unwrap(),
            stream,
            SignContext::local(),
        )
        .await
        .unwrap();
        AuthenticatedServerConnection::from_client_connection(tls.get_ref().1, &s.fingerprint())
            .unwrap();
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
        assert_eq!(tls.read_u8().await.unwrap(), 1);
    };
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let slot = admission
            .try_acquire_slot(ArrivalKind::Direct, None)
            .unwrap();
        let mut tls = timeout(
            slot.remaining(),
            pq_tls_accept_with_context(
                &tokio_rustls::TlsAcceptor::from(server.config),
                stream,
                slot.sign_context(),
            ),
        )
        .await
        .unwrap()
        .unwrap();
        let auth =
            AuthenticatedPeerConnection::from_server_connection(tls.get_ref().1, false).unwrap();
        assert_eq!(auth.fingerprint(), c.fingerprint());
        let _established = slot.into_established();
        tls.write_u8(1).await.unwrap();
        tls.flush().await.unwrap();
    };
    tokio::join!(client, server);
    println!("tcp h2 fresh proofs and response");
}

mod q {
    use quinn as stack;
    include!("endpoint.rs");
}
mod n {
    use noq as stack;
    include!("endpoint.rs");
}

#[tokio::main(worker_threads = 4)]
async fn main() {
    let arg = std::env::args().nth(1).unwrap_or("baseline".into());
    if arg == "baseline" {
        baseline();
        return;
    }
    for engine in ["quinn", "noq"] {
        let kinds = [
            HardwareMlDsa87,
            HardwareMlDsa65,
            HybridMlDsa65EcdsaP256Sha512,
            SoftwareMlDsa87,
        ];
        for (i, ck) in kinds.iter().enumerate() {
            for (j, sk) in kinds.iter().enumerate() {
                if arg != "matrix"
                    && (i != 2 || (!matches!(arg.as_str(), "extra" | "retry" | "loss") && j != 0))
                {
                    continue;
                }
                let c = deterministic_signer(*ck, [i as u8 + 1; 32]);
                let s = deterministic_signer(*sk, [j as u8 + 10; 32]);
                let cases: &[&str] = match arg.as_str() {
                    "matrix" => &["prepare", "commit", "connect", "reconnect"],
                    "negative" => &["pin", "bad-server", "bad-client", "withdrawn", "revoked"],
                    other => &[other],
                };
                let mut exporters = std::collections::HashSet::new();
                let mut spent = false;
                for &case in cases {
                    println!("BEGIN {engine} {i} {j} {case}");
                    let result = timeout(ms(3000), async {
                        if engine == "quinn" {
                            q::attempt(&c, &s, case, &mut spent).await
                        } else {
                            n::attempt(&c, &s, case, &mut spent).await
                        }
                    })
                    .await
                    .expect("experiment hung");
                    if let Some(exporter) = result {
                        assert!(exporters.insert(exporter));
                    }
                    match case {
                        "prepare" => assert!(!spent),
                        "commit" => {
                            assert!(spent);
                        }
                        "connect" | "reconnect" => assert!(spent),
                        _ => {}
                    }
                    println!("END {case}");
                }
            }
        }
    }
}

// The single hardware worker is held until the driver releases it.
struct Slow(IdentitySigner, std::sync::mpsc::Receiver<()>);
impl HardwareSigningJob for Slow {
    fn sign_attempt(&mut self, m: &[u8], _: &AttemptGuard) -> Result<Vec<u8>, JobFailure> {
        self.1
            .recv_timeout(ms(1500))
            .expect("driver must release worker");
        Ok(self.0.sign(m)?)
    }
    fn reopen(&mut self) -> Result<(), JobFailure> {
        unreachable!()
    }
}
fn check_limits() {
    let clock = FakeSigningClock::new();
    let admission =
        ServingHandshakeAdmission::new(ServingAdmissionConfig::default().with_clock(clock.clone()));
    let by = clock.now() + SERVING_HANDSHAKE_TIMEOUT;
    clock.advance(ms(9920));
    let relay = admission
        .try_acquire_slot(ArrivalKind::Relay, Some(by))
        .unwrap();
    assert_eq!(relay.remaining(), ms(80));
    clock.advance(ms(80));
    assert!(matches!(
        admission.try_acquire_slot(ArrivalKind::Relay, Some(by)),
        Err(AdmissionShed::DeadlineExpired)
    ));
    assert_eq!(DEFAULT_SIGN_TIMEOUT, ms(5000));
    println!("carried opening 9920ms leaves 80ms, expired denied, signer cap 5000ms");
}
