//! Outbound HTTPS from the Server — the ACP Registry (catalog, quarantine list and binary
//! archive downloads) and models.dev pricing — verifies servers against the operating system's
//! trust store rather than a bundled root set alone. The trust store is named in the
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

use trusted_certificate::TrustedCertificate;

#[test]
fn outbound_https_honours_the_operating_systems_trust_store() {
    let trust = TrustedCertificate::mint("Outbound TLS test authority");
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
        .block_on(exercise_outbound_https(trust));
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

async fn exercise_outbound_https(trust: TrustedCertificate) {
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
