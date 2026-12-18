//! Dedicated Apple Secure Enclave capability probe and ML-DSA-65 / ML-DSA-87
//! validation harness (Issue #1147, Spec #1130, Decision #1129).
//!
//! Why this exists outside the shipping `shaman` binary:
//! - On macOS 26+ hardware, `--identity hardware` automatically prefers
//!   ML-DSA-87 over ML-DSA-65, and shipping binaries carry zero test overrides.
//! - This harness exercises BOTH ML-DSA-87 and ML-DSA-65 directly against
//!   macOS's Secure Enclave — including `AppleKeyEnvelope` persistence,
//!   reopen, independent `libcrux-ml-dsa` verification, mutual TLS 1.3
//!   (`X25519MLKEM768`) handshake, and `unstable-3` relay login/proof — using
//!   strictly disposable keys and optional disposable Keychain items that are
//!   cleaned up on exit.
//!
//! Usage (on macOS):
//! ```sh
//! # CI / macOS 26 capability probe (in-memory envelope store, no Keychain mutation):
//! cargo run --locked --example pq_apple_harness -- --mode probe
//!
//! # Physical Apple silicon ML-DSA-65 full end-to-end harness (with disposable Keychain):
//! cargo run --locked --example pq_apple_harness -- --mode 65 --keychain
//!
//! # Physical Apple silicon both ML-DSA-65 and ML-DSA-87 end-to-end harness:
//! cargo run --locked --example pq_apple_harness -- --mode both --keychain
//! ```

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("pq_apple_harness is only supported on macOS (Apple Secure Enclave).");
    std::process::exit(0);
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    match macos::run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("pq_apple_harness failed: {err:#}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::{
        fs::OpenOptions,
        io::Write,
        net::{Ipv4Addr, SocketAddr},
        process::{Command, ExitCode},
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };

    use anyhow::{Context, Result, bail};
    use clap::{Parser, ValueEnum};
    use core_foundation::data::CFData;
    use rustls::pki_types::ServerName;
    use security_framework::{
        item::{
            ItemAddOptions, ItemAddValue, ItemClass, ItemSearchOptions, Location, SearchResult,
        },
        os::macos::keychain::SecKeychain,
    };
    use serde::Serialize;
    use shaman_identity::{
        AppleEnvelopeAlgorithm, AppleKeyEnvelope, CallbackSigner, CanonicalIdentity,
        IdentitySigner, ML_DSA_65_PUBLIC_KEY_LEN, ML_DSA_65_SIGNATURE_LEN,
        ML_DSA_87_PUBLIC_KEY_LEN, ML_DSA_87_SIGNATURE_LEN, SignContext,
        testing::deterministic_signer,
    };
    use shaman_macos_enclave::{AlgorithmSupport, ErrorKind, Key, KeyAlgorithm};
    use shaman_pairing::{
        MULTIPLEXED, SERVING_IDENTITY_NAME,
        pq::{
            ClientEligibility, pq_client_config, pq_server_config, pq_tls_accept_with_context,
            pq_tls_connect_with_context,
        },
        relay::v2::PqDialer,
    };
    use shaman_relay::{
        Admission, AdmissionRule, Identity as RelayIdentity, RelayConfig, ScriptedProvider,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use tokio_rustls::{TlsAcceptor, TlsConnector};
    use uuid::Uuid;

    const HARNESS_KEYCHAIN_SERVICE: &str = "ai.shaman.pq-apple-harness.disposable";

    #[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
    enum Mode {
        /// Probe Secure Enclave availability and P-256, ML-DSA-87, ML-DSA-65
        /// create/sign/verify/reopen. Skips only confirmed lack of support.
        Probe,
        /// Run the dedicated ML-DSA-65 end-to-end validation harness (create,
        /// envelope persistence, reopen, sign, independent verify, PQ mTLS 1.3
        /// handshake, and `unstable-3` relay login/proof).
        #[value(name = "65")]
        MlDsa65,
        /// Run the end-to-end validation harness for BOTH ML-DSA-65 and ML-DSA-87.
        Both,
    }

    #[derive(Debug, Parser)]
    #[command(
        name = "pq_apple_harness",
        about = "Apple Secure Enclave capability probe and dedicated ML-DSA-65/87 validation harness"
    )]
    struct Cli {
        #[arg(long, value_enum, default_value_t = Mode::Probe)]
        mode: Mode,
        /// Persist disposable AppleKeyEnvelope blobs in the user's login keychain
        /// under a unique UUID item (cleaned up automatically on exit).
        #[arg(long)]
        keychain: bool,
        /// Fail if ML-DSA-87 or ML-DSA-65 reports confirmed lack of support.
        #[arg(long)]
        require_ml_dsa: bool,
        /// Emit structured JSON on stdout.
        #[arg(long)]
        json: bool,
    }

    #[derive(Debug, Serialize)]
    struct AlgorithmReport {
        algorithm: String,
        supports_api: bool,
        outcome: String,
        create_ms: Option<u64>,
        reopen_ms: Option<u64>,
        sign_ms: Option<u64>,
        independent_verify_passed: bool,
        mtls_round_trip_passed: Option<bool>,
        relay_unstable3_proof_passed: Option<bool>,
        keychain_round_trip_passed: Option<bool>,
        fingerprint_prefix: Option<String>,
        detail: String,
    }

    #[derive(Debug, Serialize)]
    struct HarnessReport {
        mode: String,
        os_version: String,
        os_build: String,
        arch: String,
        secure_enclave_available: bool,
        keychain_exercised: bool,
        algorithms: Vec<AlgorithmReport>,
    }

    struct DisposableKeychainItem {
        service: String,
        account: String,
    }

    impl DisposableKeychainItem {
        fn write(account: String, bytes: &[u8]) -> Result<Self> {
            let keychain =
                SecKeychain::open("login.keychain").context("open macOS login.keychain")?;
            let mut add = ItemAddOptions::new(ItemAddValue::Data {
                class: ItemClass::generic_password(),
                data: CFData::from_buffer(bytes),
            });
            add.set_location(Location::FileKeychain(keychain))
                .set_service(HARNESS_KEYCHAIN_SERVICE)
                .set_account_name(&account)
                .set_label("Shaman PQ Validation Harness (disposable)");
            add.add()
                .context("write disposable envelope to login.keychain")?;
            Ok(Self {
                service: HARNESS_KEYCHAIN_SERVICE.to_owned(),
                account,
            })
        }

        fn read(&self) -> Result<Vec<u8>> {
            let keychain =
                SecKeychain::open("login.keychain").context("open macOS login.keychain")?;
            let mut search = ItemSearchOptions::new();
            search
                .keychains(&[keychain])
                .class(ItemClass::generic_password())
                .service(&self.service)
                .account(&self.account)
                .load_data(true);
            let results = search
                .search()
                .context("read disposable envelope from login.keychain")?;
            for item in results {
                if let SearchResult::Data(bytes) = item {
                    return Ok(bytes);
                }
            }
            bail!(
                "disposable keychain item {} not found after write",
                self.account
            )
        }
    }

    impl Drop for DisposableKeychainItem {
        fn drop(&mut self) {
            if let Ok(keychain) = SecKeychain::open("login.keychain") {
                let mut search = ItemSearchOptions::new();
                search
                    .keychains(&[keychain])
                    .class(ItemClass::generic_password())
                    .service(&self.service)
                    .account(&self.account);
                let _ = search.delete();
            }
        }
    }

    #[derive(Debug)]
    struct AcceptAnyEligible;

    impl ClientEligibility for AcceptAnyEligible {
        fn is_eligible(
            &self,
            _identity: &CanonicalIdentity,
            _enrollment_token: Option<&shaman_pairing::invite_v2::InviteToken>,
        ) -> bool {
            true
        }
    }

    fn sw_vers(flag: &str) -> String {
        Command::new("sw_vers")
            .arg(flag)
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn parse_os_major(os_version: &str) -> Option<u32> {
        os_version.split('.').next()?.parse::<u32>().ok()
    }

    fn probe_p256() -> Result<AlgorithmReport> {
        let supports_api = shaman_macos_enclave::supports_algorithm(KeyAlgorithm::P256);
        if !supports_api {
            bail!("Secure Enclave P-256 reported unsupported despite SecureEnclave.isAvailable");
        }
        let t0 = Instant::now();
        let created = shaman_macos_enclave::create_for(KeyAlgorithm::P256)
            .context("create disposable Secure Enclave P-256 key")?;
        let create_ms = t0.elapsed().as_millis() as u64;

        let (envelope, checksum) =
            AppleKeyEnvelope::encode(AppleEnvelopeAlgorithm::P256, &created.blob)
                .context("encode P-256 AppleKeyEnvelope")?;
        let decoded_blob =
            AppleKeyEnvelope::decode_and_verify(&envelope, AppleEnvelopeAlgorithm::P256, &checksum)
                .context("decode P-256 AppleKeyEnvelope")?;

        let t1 = Instant::now();
        let opened =
            Key::open_for(KeyAlgorithm::P256, &decoded_blob).context("reopen P-256 enclave key")?;
        let reopen_ms = t1.elapsed().as_millis() as u64;
        if opened.public_key() != created.public_key {
            bail!("reopened P-256 public key mismatch");
        }

        let challenge = b"shaman-pq-apple-harness-p256-probe";
        let t2 = Instant::now();
        let sig = opened.sign(challenge).context("sign with P-256 enclave")?;
        let sign_ms = t2.elapsed().as_millis() as u64;

        // Verify via ring against the P-256 SPKI point.
        let p256_pk = shaman_identity::P256PublicKey::from_spki_der(&created.public_key)
            .context("parse P-256 SPKI")?;
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_ASN1,
            p256_pk.as_uncompressed(),
        )
        .verify(challenge, &sig)
        .map_err(|_| anyhow::anyhow!("independent ring verification failed for P-256 signature"))?;

        Ok(AlgorithmReport {
            algorithm: "P-256".to_owned(),
            supports_api,
            outcome: "supported".to_owned(),
            create_ms: Some(create_ms),
            reopen_ms: Some(reopen_ms),
            sign_ms: Some(sign_ms),
            independent_verify_passed: true,
            mtls_round_trip_passed: None,
            relay_unstable3_proof_passed: None,
            keychain_round_trip_passed: None,
            fingerprint_prefix: None,
            detail: "created, enveloped, reopened, signed, and independently verified".to_owned(),
        })
    }

    async fn exercise_ml_dsa(
        alg: KeyAlgorithm,
        run_network_checks: bool,
        use_keychain: bool,
    ) -> Result<AlgorithmReport> {
        let (alg_name, env_alg, expected_pk_len, expected_sig_len) = match alg {
            KeyAlgorithm::MlDsa87 => (
                "ML-DSA-87",
                AppleEnvelopeAlgorithm::MlDsa87,
                ML_DSA_87_PUBLIC_KEY_LEN,
                ML_DSA_87_SIGNATURE_LEN,
            ),
            KeyAlgorithm::MlDsa65 => (
                "ML-DSA-65",
                AppleEnvelopeAlgorithm::MlDsa65,
                ML_DSA_65_PUBLIC_KEY_LEN,
                ML_DSA_65_SIGNATURE_LEN,
            ),
            KeyAlgorithm::P256 => bail!("exercise_ml_dsa called with P-256"),
        };

        let support = shaman_macos_enclave::algorithm_support(alg);
        if !support.is_supported() {
            let (outcome, detail) = match support {
                AlgorithmSupport::MissingSdkSupport => (
                    "missing_sdk_support",
                    "built without macOS 26 SDK support (compiled against SDK < 26)",
                ),
                AlgorithmSupport::NoSecureEnclave => {
                    ("confirmed_unsupported", "this Mac has no Secure Enclave")
                }
                AlgorithmSupport::UnsupportedOsVersion => (
                    "confirmed_unsupported",
                    "confirmed unsupported by macOS version (requires macOS 26 or later)",
                ),
                AlgorithmSupport::Supported => unreachable!(),
            };
            return Ok(AlgorithmReport {
                algorithm: alg_name.to_owned(),
                supports_api: false,
                outcome: outcome.to_owned(),
                create_ms: None,
                reopen_ms: None,
                sign_ms: None,
                independent_verify_passed: false,
                mtls_round_trip_passed: None,
                relay_unstable3_proof_passed: None,
                keychain_round_trip_passed: None,
                fingerprint_prefix: None,
                detail: detail.to_owned(),
            });
        }

        let t0 = Instant::now();
        let created = match shaman_macos_enclave::create_for(alg) {
            Ok(created) => created,
            Err(err) if err.kind() == ErrorKind::AlgorithmUnsupported => {
                return Ok(AlgorithmReport {
                    algorithm: alg_name.to_owned(),
                    supports_api: true,
                    outcome: "confirmed_unsupported".to_owned(),
                    create_ms: None,
                    reopen_ms: None,
                    sign_ms: None,
                    independent_verify_passed: false,
                    mtls_round_trip_passed: None,
                    relay_unstable3_proof_passed: None,
                    keychain_round_trip_passed: None,
                    fingerprint_prefix: None,
                    detail: format!("confirmed unsupported by Secure Enclave: {err}"),
                });
            }
            Err(err) => {
                bail!(
                    "unexpected Secure Enclave {alg_name} create failure ({:?}): {err}",
                    err.kind()
                );
            }
        };
        let create_ms = t0.elapsed().as_millis() as u64;

        if created.public_key.len() != expected_pk_len {
            bail!(
                "{alg_name} public key length mismatch: got {}, expected {expected_pk_len}",
                created.public_key.len()
            );
        }

        let identity = match alg {
            KeyAlgorithm::MlDsa87 => {
                let pk: [u8; ML_DSA_87_PUBLIC_KEY_LEN] = created
                    .public_key
                    .as_slice()
                    .try_into()
                    .context("ML-DSA-87 pk bytes")?;
                CanonicalIdentity::hardware_ml_dsa_87(&pk)
            }
            KeyAlgorithm::MlDsa65 => {
                let pk: [u8; ML_DSA_65_PUBLIC_KEY_LEN] = created
                    .public_key
                    .as_slice()
                    .try_into()
                    .context("ML-DSA-65 pk bytes")?;
                CanonicalIdentity::hardware_ml_dsa_65(&pk)
            }
            KeyAlgorithm::P256 => unreachable!(),
        };

        // Wrap in Shaman AppleKeyEnvelope, persist to temp file (or disposable Keychain), and reload.
        let (envelope_bytes, checksum_hex) = AppleKeyEnvelope::encode(env_alg, &created.blob)
            .with_context(|| format!("encode {alg_name} AppleKeyEnvelope"))?;

        let (persisted_bytes, _keychain_guard, keychain_passed) = if use_keychain {
            let account = format!("disposable-{}-{}", alg_name.to_lowercase(), Uuid::new_v4());
            let item = DisposableKeychainItem::write(account, &envelope_bytes)?;
            let read_back = item.read()?;
            (read_back, Some(item), Some(true))
        } else {
            let dir = tempfile::tempdir().context("tempdir for envelope persistence")?;
            let path = dir.path().join("enclave-envelope.bin");
            std::fs::write(&path, &envelope_bytes).context("write temp envelope")?;
            let read_back = std::fs::read(&path).context("read back temp envelope")?;
            (read_back, None, None)
        };

        let verified_blob =
            AppleKeyEnvelope::decode_and_verify(&persisted_bytes, env_alg, &checksum_hex)
                .with_context(|| format!("verify {alg_name} AppleKeyEnvelope before reopen"))?;

        let t1 = Instant::now();
        let reopened = Key::open_for(alg, &verified_blob)
            .with_context(|| format!("reopen Secure Enclave {alg_name} from envelope"))?;
        let reopen_ms = t1.elapsed().as_millis() as u64;
        if reopened.public_key() != created.public_key {
            bail!("{alg_name} reopened public key mismatch");
        }

        let challenge = format!("shaman-pq-apple-harness-{alg_name}-verify");
        let t2 = Instant::now();
        let sig = reopened
            .sign(challenge.as_bytes())
            .with_context(|| format!("sign challenge with Secure Enclave {alg_name}"))?;
        let sign_ms = t2.elapsed().as_millis() as u64;
        if sig.len() != expected_sig_len {
            bail!(
                "{alg_name} signature length mismatch: got {}, expected {expected_sig_len}",
                sig.len()
            );
        }
        identity
            .verify(challenge.as_bytes(), &sig)
            .with_context(|| {
                format!("independent libcrux-ml-dsa verification failed for {alg_name}")
            })?;
        if identity.verify(b"altered-challenge", &sig).is_ok() {
            bail!("{alg_name} signature unexpectedly verified an altered message");
        }

        // Verify cross-thread reopen + sign + verify.
        let blob_copy = verified_blob.clone();
        let id_copy = identity.clone();
        let cross_sig = std::thread::spawn(move || -> Result<Vec<u8>> {
            let k = Key::open_for(alg, &blob_copy)?;
            Ok(k.sign(b"cross-thread-reopen-check")?)
        })
        .join()
        .map_err(|_| anyhow::anyhow!("cross-thread reopen panicked"))??;
        id_copy
            .verify(b"cross-thread-reopen-check", &cross_sig)
            .with_context(|| format!("cross-thread {alg_name} signature failed verification"))?;

        let (mtls_passed, relay_passed) = if run_network_checks {
            let key_slot = Arc::new(Mutex::new(reopened));
            let signer = IdentitySigner::new(CallbackSigner::new(identity.clone(), move |msg| {
                key_slot
                    .lock()
                    .expect("enclave key mutex")
                    .sign(msg)
                    .map_err(|err| {
                        if err.kind() == ErrorKind::PermanentChipRefusal {
                            shaman_identity::SignError::permanent(err.to_string())
                        } else {
                            shaman_identity::SignError::transient(err.to_string())
                        }
                    })
            }));
            run_mtls_and_relay_checks(&signer).await?;
            (Some(true), Some(true))
        } else {
            (None, None)
        };

        let fp = identity.fingerprint().to_hex();
        Ok(AlgorithmReport {
            algorithm: alg_name.to_owned(),
            supports_api: true,
            outcome: "supported".to_owned(),
            create_ms: Some(create_ms),
            reopen_ms: Some(reopen_ms),
            sign_ms: Some(sign_ms),
            independent_verify_passed: true,
            mtls_round_trip_passed: mtls_passed,
            relay_unstable3_proof_passed: relay_passed,
            keychain_round_trip_passed: keychain_passed,
            fingerprint_prefix: Some(fp[..16].to_owned()),
            detail: if run_network_checks {
                "created, enveloped, reopened, signed, independently verified, completed PQ mTLS 1.3 and unstable-3 relay proof".to_owned()
            } else {
                "created, enveloped, reopened, signed, and independently verified".to_owned()
            },
        })
    }

    async fn run_mtls_and_relay_checks(server_signer: &IdentitySigner) -> Result<()> {
        let peer_signer =
            deterministic_signer(shaman_identity::IdentityKind::SoftwareMlDsa87, [0x42; 32]);

        // 1. Direct fresh mutual TLS 1.3 (X25519MLKEM768) round-trip proving real enclave key.
        let server_tls = pq_server_config(
            server_signer,
            Arc::new(AcceptAnyEligible),
            vec![MULTIPLEXED.to_vec()],
            false,
        )
        .context("build PQ server TLS config for enclave key")?;
        let client_tls = pq_client_config(
            server_signer.fingerprint(),
            &peer_signer,
            None,
            vec![MULTIPLEXED.to_vec()],
        )
        .context("build PQ client TLS config")?;

        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .context("bind local mTLS listener")?;
        let addr = listener.local_addr()?;
        let acceptor = TlsAcceptor::from(server_tls.config);
        let server_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await?;
            let mut tls =
                pq_tls_accept_with_context(&acceptor, tcp, SignContext::inbound()).await?;
            let mut buf = [0u8; 16];
            tls.read_exact(&mut buf).await?;
            tls.write_all(&buf).await?;
            tls.flush().await?;
            Ok::<(), anyhow::Error>(())
        });

        let tcp = TcpStream::connect(addr).await?;
        let connector = TlsConnector::from(client_tls.config);
        let server_name = ServerName::try_from(SERVING_IDENTITY_NAME)?;
        let mut client_tls_stream =
            pq_tls_connect_with_context(&connector, server_name, tcp, SignContext::local()).await?;
        let payload = b"apple-se-mtls-ok";
        client_tls_stream.write_all(payload).await?;
        client_tls_stream.flush().await?;
        let mut echo = [0u8; 16];
        client_tls_stream.read_exact(&mut echo).await?;
        if &echo != payload {
            bail!("mTLS echo payload mismatch");
        }
        server_task.await??;

        // 2. Real unstable-3 relay login + challenge proof under the real enclave key.
        let relay_dir = tempfile::tempdir().context("relay tempdir")?;
        let provider = Arc::new(ScriptedProvider::new().standing_in_for("github"));
        let admission = Admission::by([provider.clone() as Arc<dyn AdmissionRule>]);
        let probe = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).await?;
        let relay_socket = probe.local_addr()?;
        drop(probe);
        let relay_addr = format!("http://{relay_socket}");
        let cfg = RelayConfig::new(
            relay_socket,
            relay_dir.path().join("relay.db"),
            relay_addr.clone(),
        )
        .with_connection_log(std::io::sink())
        .with_admission(admission)
        .with_greeting_timeout(Duration::from_secs(5))
        .with_join_timeout(Duration::from_secs(5));
        let relay = shaman_relay::start(cfg, provider.clone())
            .await
            .context("start in-process unstable-3 relay")?;

        let dialer = PqDialer::new();
        let (mut conv, login) = dialer
            .open(&relay_addr, server_signer, Duration::from_secs(5))
            .await
            .map_err(|err| anyhow::anyhow!("open unstable-3 relay: {err:?}"))?;
        if login.is_some() {
            bail!("fresh relay unexpectedly reported existing login");
        }
        conv.say(&shaman_relay_protocol::v2::ServerMessage::BeginLogin {
            hostname: "apple-harness".to_owned(),
        })
        .await
        .map_err(|err| anyhow::anyhow!("BeginLogin: {err:?}"))?;
        let shaman_relay_protocol::v2::RelayMessage::LoginStarted { user_code, .. } = conv
            .hear()
            .await
            .ok_or_else(|| anyhow::anyhow!("relay closed before LoginStarted"))?
        else {
            bail!("expected LoginStarted");
        };
        if !provider.approve(
            &user_code,
            RelayIdentity {
                subject: "apple-harness".to_owned(),
                username: "apple-harness-user".to_owned(),
            },
        ) {
            bail!("scripted provider rejected login approval");
        }
        match conv.hear().await {
            Some(shaman_relay_protocol::v2::RelayMessage::LoginDone { .. }) => {}
            other => bail!("expected LoginDone, got {other:?}"),
        }
        conv.close().await;

        // Reconnect and prove standing login afresh with the real Secure Enclave key.
        let (conv2, account) = dialer
            .open(&relay_addr, server_signer, Duration::from_secs(5))
            .await
            .map_err(|err| anyhow::anyhow!("reopen unstable-3 relay after login: {err:?}"))?;
        if account.is_none() {
            bail!("standing login missing on second unstable-3 proof");
        }
        conv2.close().await;
        relay.shutdown().await.context("shutdown relay")?;
        Ok(())
    }

    fn write_github_step_summary(report: &HarnessReport) {
        let Ok(summary_path) = std::env::var("GITHUB_STEP_SUMMARY") else {
            return;
        };
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(summary_path)
        else {
            return;
        };
        let _ = writeln!(
            file,
            "### macOS Secure Enclave Capability Probe (`{}` / `{}`, `{}`)\n",
            report.os_version, report.os_build, report.arch
        );
        let _ = writeln!(
            file,
            "- `SecureEnclave.isAvailable`: `{}`",
            report.secure_enclave_available
        );
        let _ = writeln!(
            file,
            "\n| Algorithm | API supported | Outcome | Create (ms) | Reopen (ms) | Sign (ms) | Verified | Detail |"
        );
        let _ = writeln!(file, "| --- | --- | --- | ---: | ---: | ---: | --- | --- |");
        for a in &report.algorithms {
            let fmt_opt = |v: Option<u64>| v.map_or_else(|| "-".to_owned(), |n| n.to_string());
            let _ = writeln!(
                file,
                "| {} | {} | `{}` | {} | {} | {} | {} | {} |",
                a.algorithm,
                a.supports_api,
                a.outcome,
                fmt_opt(a.create_ms),
                fmt_opt(a.reopen_ms),
                fmt_opt(a.sign_ms),
                a.independent_verify_passed,
                a.detail,
            );
        }
        let _ = writeln!(file);
    }

    pub fn run() -> Result<ExitCode> {
        let cli = Cli::parse();
        let os_version = sw_vers("-productVersion");
        let os_build = sw_vers("-buildVersion");
        let arch = std::env::consts::ARCH.to_owned();
        let available = shaman_macos_enclave::is_available();
        if !available {
            bail!("SecureEnclave.isAvailable is false on macOS {os_version} ({os_build}, {arch})");
        }

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("build tokio runtime")?;

        let mut algorithms = Vec::new();
        match cli.mode {
            Mode::Probe => {
                algorithms.push(probe_p256()?);
                algorithms.push(rt.block_on(exercise_ml_dsa(
                    KeyAlgorithm::MlDsa87,
                    false,
                    cli.keychain,
                ))?);
                algorithms.push(rt.block_on(exercise_ml_dsa(
                    KeyAlgorithm::MlDsa65,
                    false,
                    cli.keychain,
                ))?);
            }
            Mode::MlDsa65 => {
                algorithms.push(rt.block_on(exercise_ml_dsa(
                    KeyAlgorithm::MlDsa65,
                    true,
                    cli.keychain,
                ))?);
            }
            Mode::Both => {
                algorithms.push(rt.block_on(exercise_ml_dsa(
                    KeyAlgorithm::MlDsa65,
                    true,
                    cli.keychain,
                ))?);
                algorithms.push(rt.block_on(exercise_ml_dsa(
                    KeyAlgorithm::MlDsa87,
                    true,
                    cli.keychain,
                ))?);
            }
        }

        let report = HarnessReport {
            mode: format!("{:?}", cli.mode).to_lowercase(),
            os_version: os_version.clone(),
            os_build,
            arch,
            secure_enclave_available: available,
            keychain_exercised: cli.keychain,
            algorithms,
        };

        write_github_step_summary(&report);

        if cli.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            println!(
                "Apple Secure Enclave harness (mode={}, macOS {} {}, arch={}, keychain={})",
                report.mode,
                report.os_version,
                report.os_build,
                report.arch,
                report.keychain_exercised
            );
            for a in &report.algorithms {
                println!(
                    "  - {:9} api={:<5} outcome={:<21} create={:?}ms reopen={:?}ms sign={:?}ms verify={} mtls={:?} relay={:?} :: {}",
                    a.algorithm,
                    a.supports_api,
                    a.outcome,
                    a.create_ms,
                    a.reopen_ms,
                    a.sign_ms,
                    a.independent_verify_passed,
                    a.mtls_round_trip_passed,
                    a.relay_unstable3_proof_passed,
                    a.detail
                );
            }
        }

        let missing_sdk: Vec<&str> = report
            .algorithms
            .iter()
            .filter(|a| a.outcome == "missing_sdk_support")
            .map(|a| a.algorithm.as_str())
            .collect();
        if !missing_sdk.is_empty() && parse_os_major(&os_version).is_some_and(|major| major >= 26) {
            bail!(
                "binary was built without macOS 26 SDK support for {:?} on macOS {os_version}",
                missing_sdk
            );
        }

        let missing_ml_dsa: Vec<&str> = report
            .algorithms
            .iter()
            .filter(|a| a.algorithm.starts_with("ML-DSA-") && a.outcome != "supported")
            .map(|a| a.algorithm.as_str())
            .collect();

        if !missing_ml_dsa.is_empty() {
            if parse_os_major(&os_version).is_some_and(|major| major >= 26) {
                eprintln!(
                    "::warning::macOS {os_version} reported confirmed lack of Secure Enclave support for {:?}. If runner support was previously demonstrated, investigate as a regression (#1129).",
                    missing_ml_dsa
                );
            }
            if cli.require_ml_dsa {
                bail!(
                    "--require-ml-dsa set, but {:?} reported confirmed unsupported on macOS {os_version}",
                    missing_ml_dsa
                );
            }
        }

        Ok(ExitCode::SUCCESS)
    }
}
