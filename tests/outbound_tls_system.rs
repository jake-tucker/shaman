//! Outbound HTTPS from the Server — the ACP Registry (catalog, quarantine list and binary
//! archive downloads) and models.dev pricing — verifies servers against the operating system's
//! trust store rather than a bundled root set alone; and a GitHub Enterprise Server signed
//! by a corporate CA is reached over HTTPS: through the trust store where a test can put
//! the CA there (Linux), and on every platform where `outbound_tls` is told to trust it,
//! without touching the machine's trust store. The trust store is named in the
//! environment on Linux, so this binary holds this one test alone.

use std::{
    io::Write as _,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Json, Router, body::Bytes, http::StatusCode, routing::get};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use serde_json::json;
use shaman::{
    pricing::{ModelsDevModel, PricingSource},
    protocol::{AcpChannel, Cost, ModelId, ProviderId, RegistryInstallRequest, Usage},
    provider::{AcpInstalls, AcpRegistryAccess, AcpRuntime, ProviderRegistry, ProviderRuntime},
    server::ServerClock,
};
use tokio::net::TcpListener;

#[path = "support/trusted_certificate.rs"]
mod trusted_certificate;

// The fake GitHub the Forge suites share, served here over TLS.
#[allow(dead_code)]
#[path = "support/fake_github.rs"]
mod fake_github;

use fake_github::{FakeGithub, FakeResponse, Flavor};
use trusted_certificate::TrustedCertificate;

#[test]
fn outbound_https_honours_the_operating_systems_trust_store() {
    // The machine's own CA, as a corporate one would be: its certificate names loopback,
    // which the ACP Registry and pricing are served on, and the test's GHES.
    let trust =
        TrustedCertificate::mint_for("Outbound TLS test authority", &["127.0.0.1", GHES_HOST]);
    // SAFETY: nothing else in this process reads or writes the environment while it changes:
    // the binary holds this one test, and no runtime has started yet.
    unsafe {
        for name in [
            "http_proxy",
            "https_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
            "REQUEST_METHOD",
        ] {
            std::env::remove_var(name);
        }
        // Keep loopback off any host OS proxy configuration while still exercising the
        // production HTTP clients.
        std::env::set_var("NO_PROXY", "127.0.0.1,localhost");
        // On Linux the operating system's trust store is the certificate bundle this names,
        // which a machine's own CA would be added to.
        std::env::set_var("SSL_CERT_FILE", &trust.bundle);
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            exercise_outbound_https(&trust).await;
            reach_ghes_signed_by_a_corporate_ca(&trust).await;
        });
}

fn tar_gz_tool() -> (Vec<u8>, String) {
    let mut tar_bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut tar_bytes);
        let program = b"#!/bin/sh\necho acp\n";
        let mut header = tar::Header::new_gnu();
        header.set_size(program.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder
            .append_data(&mut header, "tool", &program[..])
            .unwrap();
        builder.finish().unwrap();
    }
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&tar_bytes).unwrap();
    let archive = encoder.finish().unwrap();
    let digest = ring::digest::digest(&ring::digest::SHA256, &archive);
    let hex = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    (archive, hex)
}

async fn exercise_outbound_https(trust: &TrustedCertificate) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
    let (archive, sha256) = tar_gz_tool();
    let archive_url = format!("{base}/files/tool.tar.gz");
    let build = json!({
        "archive": archive_url,
        "cmd": "./tool",
        "sha256": sha256,
    });
    let manifest = json!({
        "version": "1.0.0",
        "agents": [{
            "id": "tool",
            "name": "Tool",
            "version": "1.0.0",
            "distribution": {
                "binary": {
                    "linux-x86_64": build,
                    "linux-aarch64": build,
                    "linux-x86_64-musl": build,
                    "linux-aarch64-musl": build,
                    "darwin-aarch64": build,
                    "darwin-x86_64": build,
                    "windows-x86_64": build,
                    "windows-aarch64": build,
                }
            }
        }],
        "extensions": []
    });
    let pricing_json = json!({
        "openai": {
            "models": {
                "priced-model": {
                    "cost": { "input": 2.0, "output": 4.0 }
                }
            }
        }
    });
    let archive_bytes = Bytes::from(archive);
    let quarantine_hits = Arc::new(AtomicUsize::new(0));
    let quarantine_counter = quarantine_hits.clone();
    let app = Router::new()
        .route("/registry.json", get(move || async move { Json(manifest) }))
        .route(
            "/quarantine.json",
            get(move || {
                let quarantine_counter = quarantine_counter.clone();
                async move {
                    quarantine_counter.fetch_add(1, Ordering::AcqRel);
                    (StatusCode::OK, "{}")
                }
            }),
        )
        .route(
            "/files/tool.tar.gz",
            get(move || async move { (StatusCode::OK, archive_bytes) }),
        )
        .route("/api.json", get(move || async move { Json(pricing_json) }));

    let acceptor = trust.acceptor();
    let handshakes = Arc::new(AtomicUsize::new(0));
    let attempted = handshakes.clone();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let app = app.clone();
            let attempted = attempted.clone();
            tokio::spawn(async move {
                attempted.fetch_add(1, Ordering::AcqRel);
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), TowerToHyperService::new(app))
                    .await;
            });
        }
    });

    let registry_dir = tempfile::tempdir().unwrap();
    let provider_registry = ProviderRegistry::launching_acp_with(
        Vec::new(),
        Arc::new(|provider| Arc::new(AcpRuntime::new(provider)) as Arc<dyn ProviderRuntime>),
    );
    let installs = AcpInstalls::new(
        registry_dir.path(),
        provider_registry,
        AcpRegistryAccess::default()
            .with_registry_urls(
                format!("{base}/registry.json"),
                format!("{base}/quarantine.json"),
            )
            .with_fetch_timeout(Duration::from_secs(5))
            .with_download_timeout(Duration::from_secs(5)),
        ServerClock::default(),
    );

    let pricing_dir = tempfile::tempdir().unwrap();
    let pricing = PricingSource::new(pricing_dir.path())
        .with_source_endpoint(format!("{base}/api.json"))
        .with_fetch_timeout(Duration::from_secs(5));
    let usage = Usage {
        fresh_input_tokens: Some(1_000_000),
        ..Usage::default()
    };
    let model = ModelsDevModel::new("openai", ModelId::new("priced-model"));

    if cfg!(target_os = "linux") {
        // On Linux `SSL_CERT_FILE` added our custom CA to the trust store, so both the
        // ACP Registry (catalog, quarantine list and binary archive download) and models.dev
        // pricing succeed over HTTPS — proving they use the OS trust store rather than
        // bundled webpki roots.
        let catalog = installs
            .catalog(true)
            .await
            .expect("read the ACP Registry over a CA the trust store trusts");
        assert_eq!(catalog.entries.len(), 1);
        assert_eq!(catalog.entries[0].id.as_str(), "tool");
        assert!(
            quarantine_hits.load(Ordering::Acquire) > 0,
            "quarantine.json was read over the custom CA"
        );

        let installed = installs
            .install(
                &ProviderId::new("tool"),
                RegistryInstallRequest {
                    channel: Some(AcpChannel::Binary),
                },
            )
            .await
            .expect("download and install a binary build over a CA the trust store trusts");
        assert_eq!(installed.version, "1.0.0");

        let estimated = pricing
            .estimate(&model, &usage)
            .await
            .expect("fetch models.dev pricing over a CA the trust store trusts");
        assert_eq!(estimated.cost(), Cost::from_usd(2.0).unwrap());
    } else {
        // On macOS and Windows a test cannot add a CA to the OS trust store, so our custom
        // CA is refused cleanly by both clients.
        let unreachable = installs
            .catalog(true)
            .await
            .expect_err("a CA not in the OS trust store is refused");
        assert!(
            unreachable.to_string().contains("certificate")
                && unreachable.to_string().contains("trust store"),
            "expected trust-store refusal, got: {unreachable}"
        );
        assert_eq!(pricing.estimate(&model, &usage).await, None);
        assert!(
            !pricing_dir.path().join("models-dev-pricing.json").exists(),
            "an untrusted certificate writes no pricing cache"
        );
    }

    assert!(
        handshakes.load(Ordering::Acquire) >= 2,
        "both outbound HTTPS clients did dial"
    );

    // On every platform (Linux included, where `SSL_CERT_FILE` holds `trust`), a server
    // presenting a certificate issued by a different, untrusted CA is refused by
    // `PricingSource`'s default client without writing a cache file.
    let untrusted = TrustedCertificate::mint("Untrusted pricing test authority");
    let untrusted_listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let untrusted_endpoint = format!(
        "https://{}/api.json",
        untrusted_listener.local_addr().unwrap()
    );
    let untrusted_acceptor = untrusted.acceptor();
    let untrusted_handshakes = Arc::new(AtomicUsize::new(0));
    let untrusted_attempted = untrusted_handshakes.clone();
    let untrusted_server = tokio::spawn(async move {
        while let Ok((stream, _)) = untrusted_listener.accept().await {
            untrusted_attempted.fetch_add(1, Ordering::AcqRel);
            let _ = untrusted_acceptor.accept(stream).await;
        }
    });
    let untrusted_pricing_dir = tempfile::tempdir().unwrap();
    let untrusted_pricing = PricingSource::new(untrusted_pricing_dir.path())
        .with_source_endpoint(untrusted_endpoint)
        .with_fetch_timeout(Duration::from_secs(5));
    assert_eq!(untrusted_pricing.estimate(&model, &usage).await, None);
    assert!(
        !untrusted_pricing_dir
            .path()
            .join("models-dev-pricing.json")
            .exists()
    );
    assert!(
        untrusted_handshakes.load(Ordering::Acquire) > 0,
        "the default pricing client did dial the untrusted server"
    );

    untrusted_server.abort();
    server.abort();
}

/// The DNS name of the test's GitHub Enterprise Server, which resolves to loopback for
/// its clients alone.
const GHES_HOST: &str = "ghes.corp.example";

/// A GitHub Enterprise Server whose certificate the machine's corporate CA signed is
/// reached over HTTPS, REST and GraphQL alike. Where the operating system's trust store
/// holds that CA — on Linux, the bundle `SSL_CERT_FILE` names, as `TrustedCertificate`
/// injects it — the production TLS configuration reaches it as it is; a test cannot add
/// a CA to the trust store of macOS or Windows without touching the machine's, so there
/// it is refused, and reached by the same configuration told to trust that CA besides.
async fn reach_ghes_signed_by_a_corporate_ca(corporate: &TrustedCertificate) {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let ghes = FakeGithub::unserved(
        Flavor::Enterprise,
        &format!("https://{GHES_HOST}:{}", address.port()),
    );
    ghes.on(
        axum::http::Method::GET,
        "/meta",
        FakeResponse::json(json!({ "installed_version": "3.17.0" })),
    );
    ghes.on_graphql(FakeResponse::graphql_data(
        json!({ "viewer": { "login": "octocat" } }),
    ));

    let acceptor = corporate.acceptor();
    let app = ghes.router();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            let app = app.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), TowerToHyperService::new(app))
                    .await;
            });
        }
    });
    // A client of `outbound_tls`, trusting `extra_roots` besides the trust store: none,
    // as Shaman's own clients do.
    let client = |extra_roots| {
        reqwest::Client::builder()
            .use_preconfigured_tls(shaman::platform_tls_config_trusting(
                "the test's GitHub Enterprise Server",
                extra_roots,
            ))
            .resolve(GHES_HOST, address)
            .no_proxy()
            .build()
            .unwrap()
    };

    let production = ask_ghes(&client(Vec::new()), &ghes).await;
    if cfg!(target_os = "linux") {
        production.expect("reach the GHES over the CA the trust store holds");
    } else {
        let refused = production.expect_err("a CA the trust store does not hold is refused");
        assert!(
            refused_certificate(&refused),
            "expected the certificate refused, got: {refused:?}"
        );
        assert!(ghes.requests().is_empty(), "nothing reached it untrusted");
    }

    ask_ghes(&client(vec![corporate.authority()]), &ghes)
        .await
        .expect("reach the GHES over the corporate CA trusted besides the trust store");
    let asked = ghes
        .requests()
        .iter()
        .map(|request| {
            (
                request.path.clone(),
                request.authorization().map(str::to_owned),
            )
        })
        .collect::<Vec<_>>();
    let once = [
        (
            "/api/v3/meta".to_owned(),
            Some("Bearer ghp_corporate".to_owned()),
        ),
        (
            "/api/graphql".to_owned(),
            Some("Bearer ghp_corporate".to_owned()),
        ),
    ];
    assert_eq!(
        asked,
        (0..if cfg!(target_os = "linux") { 2 } else { 1 })
            .flat_map(|_| once.clone())
            .collect::<Vec<_>>()
    );

    server.abort();
}

/// Asks the GHES `ghes`, through `client`, for its version over REST and its viewer
/// over GraphQL, with a token, checking what each answers.
async fn ask_ghes(client: &reqwest::Client, ghes: &FakeGithub) -> Result<(), reqwest::Error> {
    let meta: serde_json::Value = client
        .get(ghes.rest_url("/meta"))
        .bearer_auth("ghp_corporate")
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(meta["installed_version"], "3.17.0");
    let viewer: serde_json::Value = client
        .post(ghes.graphql_url())
        .bearer_auth("ghp_corporate")
        .json(&json!({ "query": "{ viewer { login } }" }))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(viewer["data"]["viewer"]["login"], "octocat");
    Ok(())
}

/// Whether `error` came of the TLS handshake refusing a certificate, however deeply
/// it is wrapped.
fn refused_certificate(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(rustls::Error::InvalidCertificate(_)) = error.downcast_ref::<rustls::Error>() {
        return true;
    }
    if let Some(wrapped) = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::get_ref)
        && refused_certificate(wrapped)
    {
        return true;
    }
    error.source().is_some_and(refused_certificate)
}
