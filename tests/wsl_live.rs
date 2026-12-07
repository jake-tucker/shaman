//! Live Windows + WSL2 developer smoke tests (`#[ignore]`, `test(wsl_live)`).
//!
//! Run on real Windows 10/11 hardware with Store/MSI WSL2 and at least one
//! installed WSL2 distribution via:
//!
//! ```text
//! cargo nextest run --run-ignored only -E 'test(wsl_live)'
//! ```
//!
//! Set `SHAMAN_WSL_LIVE_DISTRO=<name>` to target a specific installed WSL2
//! distribution; otherwise the tests prefer WSL's default (`*`) WSL2
//! distribution and fall back to the first installed WSL2 distribution.

use std::{
    io,
    process::Stdio,
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256,
};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error as TlsError, ProtocolVersion,
    ServerConfig, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{WebPkiSupportedAlgorithms, verify_tls13_signature},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use serde_json::json;
use shaman::{
    server::{WINDOWS_HOST_PORT_END, WINDOWS_HOST_PORT_START, WSL_DISTRO_PORT_START},
    wsl::{
        WslAnchorExit, WslCommand, WslDistroInfo, WslHost, WslHostStatus, decode_wsl_output,
        platform_wsl_host,
    },
};
use shaman_pairing::{
    SERVING_IDENTITY_NAME, VmId, Wanted, platform_wsl_transport, public_key_from_certificate,
};
use shaman_tls::tls13_provider;
use subtle::ConstantTimeEq as _;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader},
    process::Command,
    sync::{oneshot::error::TryRecvError, watch},
    time::timeout,
};
use uuid::Uuid;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const LIVE_CHANNEL: &str = "wsl-live-smoke";
const WSL_OP_TIMEOUT: Duration = Duration::from_secs(30);
const TLS_IO_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT_HOLD: Duration = Duration::from_secs(18);
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(3);
const JOB_DROP_TIMEOUT: Duration = Duration::from_secs(5);

/// Test sub-range within Shaman's dedicated vsock port bands so live smoke
/// tests avoid colliding with configured production or dev WSL2 distros.
const LIVE_WSL_PORT_START: u32 = WSL_DISTRO_PORT_START + 0xF000;
const LIVE_WSL_PORT_END: u32 = WSL_DISTRO_PORT_START + 0xFFFE;
const LIVE_WIN_PORT_START: u32 = WINDOWS_HOST_PORT_START + 0xF000;
const LIVE_WIN_PORT_END: u32 = WINDOWS_HOST_PORT_END - 1;

/// Python 3 temporary helper executed inside WSL2 for the bidirectional
/// `AF_HYPERV` <-> `AF_VSOCK` pinned-key TLS 1.3 handshake smoke test.
///
/// Receives ephemeral PEM material and port configuration on stdin (ADR-0008
/// secret hygiene — no secret bytes in argv), cleans up its temporary directory
/// unconditionally, listens on `AF_VSOCK` for Direction 1 (Windows -> WSL2),
/// and dials `AF_VSOCK(VMADDR_CID_HOST, win_port)` for Direction 2
/// (WSL2 -> Windows).
const BIDIRECTIONAL_VSOCK_TLS_HELPER: &str = r#"
import base64
import errno
import json
import os
import socket
import ssl
import sys
import tempfile


def recv_exact(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise RuntimeError(f"unexpected EOF after {len(buf)}/{n} bytes")
        buf.extend(chunk)
    return bytes(buf)


def verify_pinned_tls13(ssock, expected_der, direction):
    ver = ssock.version()
    if ver != "TLSv1.3":
        raise RuntimeError(f"{direction}: expected TLSv1.3, negotiated {ver!r}")
    peer_der = ssock.getpeercert(binary_form=True)
    if peer_der != expected_der:
        raise RuntimeError(f"{direction}: peer certificate DER did not match pinned Windows cert")


def main():
    cfg = json.loads(sys.stdin.read())
    expected_win_der = base64.b64decode(cfg["win_cert_der_b64"])
    win_port = int(cfg["win_port"])
    wsl_port_start = int(cfg["wsl_port_start"])
    wsl_port_end = int(cfg["wsl_port_end"])
    cid_any = getattr(socket, "VMADDR_CID_ANY", 0xFFFFFFFF)
    cid_host = getattr(socket, "VMADDR_CID_HOST", 2)

    with tempfile.TemporaryDirectory(prefix="shaman-wsl-live-") as tmp:
        wsl_cert_path = os.path.join(tmp, "wsl-cert.pem")
        wsl_key_path = os.path.join(tmp, "wsl-key.pem")
        win_cert_path = os.path.join(tmp, "win-cert.pem")
        with open(wsl_cert_path, "w", encoding="ascii") as f:
            f.write(cfg["wsl_cert_pem"])
        with open(wsl_key_path, "w", encoding="ascii") as f:
            f.write(cfg["wsl_key_pem"])
        with open(win_cert_path, "w", encoding="ascii") as f:
            f.write(cfg["win_cert_pem"])

        server_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server_ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        server_ctx.maximum_version = ssl.TLSVersion.TLSv1_3
        server_ctx.load_cert_chain(certfile=wsl_cert_path, keyfile=wsl_key_path)
        server_ctx.load_verify_locations(cafile=win_cert_path)
        server_ctx.verify_mode = ssl.CERT_REQUIRED

        client_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        client_ctx.minimum_version = ssl.TLSVersion.TLSv1_3
        client_ctx.maximum_version = ssl.TLSVersion.TLSv1_3
        client_ctx.check_hostname = False
        client_ctx.load_cert_chain(certfile=wsl_cert_path, keyfile=wsl_key_path)
        client_ctx.load_verify_locations(cafile=win_cert_path)
        client_ctx.verify_mode = ssl.CERT_REQUIRED

        # Direction 1: WSL2 listens on AF_VSOCK and accepts Windows AF_HYPERV dial.
        listener = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        listener.settimeout(25.0)
        bound_port = None
        last_err = None
        for port in range(wsl_port_start, wsl_port_end + 1):
            try:
                listener.bind((cid_any, port))
                bound_port = port
                break
            except OSError as err:
                last_err = err
                if err.errno == errno.EADDRINUSE:
                    continue
                raise
        if bound_port is None:
            raise RuntimeError(f"could not bind AF_VSOCK listener: {last_err}")

        listener.listen(4)
        print(f"READY {bound_port}", flush=True)

        try:
            raw_conn, _ = listener.accept()
            raw_conn.settimeout(25.0)
            with raw_conn:
                with server_ctx.wrap_socket(raw_conn, server_side=True) as tls_conn:
                    verify_pinned_tls13(tls_conn, expected_win_der, "win->wsl")
                    incoming = recv_exact(tls_conn, len(b"win-to-wsl\n"))
                    if incoming != b"win-to-wsl\n":
                        raise RuntimeError(f"win->wsl: unexpected payload {incoming!r}")
                    tls_conn.sendall(b"wsl-to-win\n")
        finally:
            listener.close()

        # Direction 2: WSL2 dials AF_VSOCK(VMADDR_CID_HOST, win_port) to Windows AF_HYPERV listener.
        rev_sock = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        rev_sock.settimeout(25.0)
        with rev_sock:
            rev_sock.connect((cid_host, win_port))
            with client_ctx.wrap_socket(
                rev_sock, server_side=False, server_hostname="shaman-server"
            ) as tls_conn:
                verify_pinned_tls13(tls_conn, expected_win_der, "wsl->win")
                tls_conn.sendall(b"wsl-to-win-rev\n")
                reply = recv_exact(tls_conn, len(b"win-to-wsl-rev\n"))
                if reply != b"win-to-wsl-rev\n":
                    raise RuntimeError(f"wsl->win: unexpected payload {reply!r}")


if __name__ == "__main__":
    main()
"#;

struct EphemeralIdentity {
    cert_der: Vec<u8>,
    key_pkcs8_der: Vec<u8>,
    spki_der: Vec<u8>,
}

impl EphemeralIdentity {
    fn generate(common_name: &str) -> Self {
        let key_pair =
            KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).expect("generate ephemeral P-256 key");
        let mut params = CertificateParams::new(vec![SERVING_IDENTITY_NAME.to_owned()])
            .expect("build certificate params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![
            KeyUsagePurpose::DigitalSignature,
            KeyUsagePurpose::KeyCertSign,
        ];
        params.extended_key_usages = vec![
            ExtendedKeyUsagePurpose::ServerAuth,
            ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, common_name);
        let cert = params
            .self_signed(&key_pair)
            .expect("self-sign ephemeral identity certificate");
        let cert_der = cert.der().as_ref().to_vec();
        let spki_der = public_key_from_certificate(&CertificateDer::from(cert_der.as_slice()))
            .expect("extract SPKI from ephemeral certificate");
        let key_pkcs8_der = key_pair.serialize_der();
        Self {
            cert_der,
            key_pkcs8_der,
            spki_der,
        }
    }

    fn cert_pem(&self) -> String {
        encode_pem("CERTIFICATE", &self.cert_der)
    }

    fn key_pem(&self) -> String {
        encode_pem("PRIVATE KEY", &self.key_pkcs8_der)
    }
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    let encoded = BASE64_STANDARD.encode(der);
    let mut pem = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64 is valid ASCII"));
        pem.push('\n');
    }
    pem.push_str(&format!("-----END {label}-----\n"));
    pem
}

#[derive(Debug)]
struct PinnedServerSpki {
    expected_spki: Vec<u8>,
    algs: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedServerSpki {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        let actual = public_key_from_certificate(end_entity)?;
        if bool::from(actual.ct_eq(&self.expected_spki)) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::InappropriateHandshakeMessage {
            expect_types: vec![],
            got_type: rustls::HandshakeType::ServerKeyExchange,
        })
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

#[derive(Debug)]
struct PinnedClientSpki {
    expected_spki: Vec<u8>,
    algs: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for PinnedClientSpki {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        let actual = public_key_from_certificate(end_entity)?;
        if bool::from(actual.ct_eq(&self.expected_spki)) {
            Ok(ClientCertVerified::assertion())
        } else {
            Err(TlsError::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::InappropriateHandshakeMessage {
            expect_types: vec![],
            got_type: rustls::HandshakeType::CertificateVerify,
        })
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// Ensures Store/MSI WSL2 is installed and returns the target installed WSL2
/// distribution (honoring `SHAMAN_WSL_LIVE_DISTRO` when set, otherwise
/// preferring the default `*` WSL2 distribution).
async fn select_live_wsl2_distro(host: &dyn WslHost) -> WslDistroInfo {
    let status = timeout(WSL_OP_TIMEOUT, host.host_status())
        .await
        .expect("wsl.exe --version timed out");
    match status {
        WslHostStatus::Ready { .. } => {}
        other => panic!(
            "wsl_live requires modern Store/MSI WSL2 on Windows (`wsl --version` ready), got {other:?}"
        ),
    }

    let distros = timeout(WSL_OP_TIMEOUT, host.list_distros())
        .await
        .expect("wsl.exe --list --verbose timed out")
        .expect("wsl.exe --list --verbose failed");
    assert!(
        !distros.is_empty(),
        "wsl_live requires at least one installed WSL2 distribution (`wsl --install -d Ubuntu`)"
    );

    if let Ok(requested) = std::env::var("SHAMAN_WSL_LIVE_DISTRO")
        && !requested.trim().is_empty()
    {
        let found = distros
            .into_iter()
            .find(|d| d.name == requested.trim())
            .unwrap_or_else(|| {
                panic!(
                    "SHAMAN_WSL_LIVE_DISTRO=`{}` was not found in `wsl.exe --list --verbose`",
                    requested.trim()
                )
            });
        assert!(
            found.is_wsl2(),
            "SHAMAN_WSL_LIVE_DISTRO=`{}` is WSL{}, expected WSL2",
            found.name,
            found.version
        );
        return found;
    }

    if let Some(default_wsl2) = distros.iter().find(|d| d.is_default && d.is_wsl2()) {
        return default_wsl2.clone();
    }
    distros
        .into_iter()
        .find(WslDistroInfo::is_wsl2)
        .expect("wsl_live requires at least one WSL2 distribution (found only WSL1)")
}

/// Wakes `distro` with a lightweight `true` command and queries its per-boot
/// Hyper-V `VmId` via `wslinfo --vm-id`.
async fn wake_and_query_vm_id(host: &dyn WslHost, distro: &str) -> VmId {
    let wake = timeout(
        WSL_OP_TIMEOUT,
        host.run_command(WslCommand::exec(distro, "true", [] as [&str; 0])),
    )
    .await
    .expect("waking WSL2 distro timed out")
    .expect("could not invoke `true` inside WSL2 distro");
    assert!(
        wake.success(),
        "`true` inside WSL2 distro `{distro}` failed (exit {:?}): {}",
        wake.exit_code,
        decode_wsl_output(&wake.stderr).trim()
    );

    let vm_id = timeout(WSL_OP_TIMEOUT, host.query_vm_id(distro))
        .await
        .expect("wslinfo --vm-id timed out")
        .expect("wslinfo --vm-id failed inside WSL2 distro");
    assert_ne!(
        vm_id.0,
        Uuid::nil(),
        "wslinfo --vm-id returned a nil UUID for `{distro}`"
    );
    vm_id
}

/// Real `wsl.exe --list --verbose`, `wsl.exe --list --running --quiet`, and
/// `wslinfo --vm-id` parsing against an installed WSL2 distribution.
#[tokio::test]
#[ignore = "requires Windows with Store/MSI WSL2 and an installed WSL2 distro; run with `cargo nextest run --run-ignored only -E 'test(wsl_live)'`"]
async fn wsl_live_list_distros_and_query_vm_id() {
    let host = platform_wsl_host(LIVE_CHANNEL);
    assert!(host.is_supported());

    let distro = select_live_wsl2_distro(host.as_ref()).await;
    assert!(!distro.name.is_empty());
    assert_eq!(distro.version, 2);

    let vm_id = wake_and_query_vm_id(host.as_ref(), &distro.name).await;
    assert_ne!(vm_id.0, Uuid::nil());

    let running = timeout(WSL_OP_TIMEOUT, host.list_running_distros())
        .await
        .expect("wsl.exe --list --running --quiet timed out")
        .expect("wsl.exe --list --running --quiet failed");
    assert!(
        running.iter().any(|name| name == &distro.name),
        "expected `{}` to appear in running WSL distros after wake, got {running:?}",
        distro.name
    );
}

/// Real bidirectional `AF_HYPERV` <-> `AF_VSOCK` mutual pinned-key TLS 1.3
/// handshake against a temporary Python 3 helper inside WSL2.
#[tokio::test]
#[ignore = "requires Windows with Store/MSI WSL2, an installed WSL2 distro, and python3 inside it; run with `cargo nextest run --run-ignored only -E 'test(wsl_live)'`"]
async fn wsl_live_bidirectional_af_hyperv_af_vsock_pinned_key_tls13_handshake() {
    let host = platform_wsl_host(LIVE_CHANNEL);
    let distro = select_live_wsl2_distro(host.as_ref()).await;
    let vm_id = wake_and_query_vm_id(host.as_ref(), &distro.name).await;

    let transport = platform_wsl_transport();
    assert!(transport.can_dial());
    transport.set_vm_id(Some(vm_id));

    let win_id = EphemeralIdentity::generate("shaman-wsl-live-windows");
    let wsl_id = EphemeralIdentity::generate("shaman-wsl-live-distro");

    // Bind Windows's real `AF_HYPERV` listener for Direction 2 (WSL2 -> Windows)
    // before spawning the WSL2 helper so the helper receives the exact port.
    let mut win_listener = None;
    let mut last_bind_err = None;
    for port in LIVE_WIN_PORT_START..=LIVE_WIN_PORT_END {
        match transport.bind(Some(vm_id), port) {
            Ok(listener) => {
                win_listener = Some(listener);
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => {
                last_bind_err = Some(error);
            }
            Err(error) => panic!(
                "could not bind Windows AF_HYPERV listener on ({vm_id}, 0x{port:08X}): {error}"
            ),
        }
    }
    let win_listener = win_listener.unwrap_or_else(|| {
        panic!("could not find a free Windows AF_HYPERV port: {last_bind_err:?}")
    });
    let win_port = win_listener.port();

    let mut helper_cmd = Command::new("wsl.exe");
    helper_cmd
        .creation_flags(CREATE_NO_WINDOW)
        .env("WSL_DISABLE_WARNINGS", "1")
        .env("WSL_UTF8", "1")
        .args([
            "-d",
            &distro.name,
            "--cd",
            "/",
            "--exec",
            "python3",
            "-u",
            "-c",
            BIDIRECTIONAL_VSOCK_TLS_HELPER,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut helper = helper_cmd
        .spawn()
        .expect("spawn temporary python3 AF_VSOCK helper inside WSL2");

    let config_payload = json!({
        "wsl_cert_pem": wsl_id.cert_pem(),
        "wsl_key_pem": wsl_id.key_pem(),
        "win_cert_pem": win_id.cert_pem(),
        "win_cert_der_b64": BASE64_STANDARD.encode(&win_id.cert_der),
        "win_port": win_port,
        "wsl_port_start": LIVE_WSL_PORT_START,
        "wsl_port_end": LIVE_WSL_PORT_END,
    });
    {
        let mut stdin = helper.stdin.take().expect("helper stdin is piped");
        stdin
            .write_all(config_payload.to_string().as_bytes())
            .await
            .expect("write helper config over stdin");
        stdin.shutdown().await.expect("close helper stdin");
    }

    let stdout = helper.stdout.take().expect("helper stdout is piped");
    let mut stderr = helper.stderr.take().expect("helper stderr is piped");
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        decode_wsl_output(&buf)
    });

    let mut stdout_lines = BufReader::new(stdout).lines();
    let ready_line = match timeout(WSL_OP_TIMEOUT, stdout_lines.next_line()).await {
        Ok(Ok(Some(line))) => line,
        other => {
            let _ = helper.start_kill();
            let stderr_text = stderr_task.await.unwrap_or_default();
            panic!(
                "WSL2 python3 AF_VSOCK helper did not report READY (requires python3 inside `{}`): {other:?}\nstderr:\n{stderr_text}",
                distro.name
            );
        }
    };
    let wsl_port: u32 = ready_line
        .trim()
        .strip_prefix("READY ")
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("unexpected helper READY line: `{ready_line}`"));

    let provider = tls13_provider();
    let algs = provider.signature_verification_algorithms;

    // Direction 1: Windows dials AF_HYPERV -> WSL2 AF_VSOCK listener over pinned-key mTLS 1.3.
    let client_config = Arc::new(
        ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("configure TLS 1.3 client")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedServerSpki {
                expected_spki: wsl_id.spki_der.clone(),
                algs,
            }))
            .with_client_auth_cert(
                vec![CertificateDer::from(win_id.cert_der.clone())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(win_id.key_pkcs8_der.clone())),
            )
            .expect("configure Windows pinned client identity"),
    );
    let (_hold, wanted_rx) = watch::channel(());
    let raw_client_stream = timeout(
        TLS_IO_TIMEOUT,
        transport.dial(Some(vm_id), wsl_port, Wanted(wanted_rx)),
    )
    .await
    .expect("AF_HYPERV dial to WSL2 timed out")
    .expect("AF_HYPERV dial to WSL2 failed");

    let server_name =
        ServerName::try_from(SERVING_IDENTITY_NAME.to_owned()).expect("valid server name");
    let mut tls_client = timeout(
        TLS_IO_TIMEOUT,
        tokio_rustls::TlsConnector::from(client_config).connect(server_name, raw_client_stream),
    )
    .await
    .expect("Windows -> WSL2 pinned-key TLS 1.3 handshake timed out")
    .expect("Windows -> WSL2 pinned-key TLS 1.3 handshake failed");
    assert_eq!(
        tls_client.get_ref().1.protocol_version(),
        Some(ProtocolVersion::TLSv1_3),
        "Windows -> WSL2 must negotiate TLS 1.3"
    );

    timeout(TLS_IO_TIMEOUT, async {
        tls_client.write_all(b"win-to-wsl\n").await?;
        tls_client.flush().await?;
        let mut reply = [0u8; 11];
        tls_client.read_exact(&mut reply).await?;
        assert_eq!(&reply, b"wsl-to-win\n");
        let _ = tls_client.shutdown().await;
        Ok::<(), io::Error>(())
    })
    .await
    .expect("Windows -> WSL2 TLS exchange timed out")
    .expect("Windows -> WSL2 TLS exchange failed");

    // Direction 2: WSL2 dials AF_VSOCK(VMADDR_CID_HOST) -> Windows AF_HYPERV listener over pinned-key mTLS 1.3.
    let server_config = Arc::new(
        ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("configure TLS 1.3 server")
            .with_client_cert_verifier(Arc::new(PinnedClientSpki {
                expected_spki: wsl_id.spki_der,
                algs,
            }))
            .with_single_cert(
                vec![CertificateDer::from(win_id.cert_der)],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(win_id.key_pkcs8_der)),
            )
            .expect("configure Windows pinned server identity"),
    );

    let raw_server_stream = timeout(TLS_IO_TIMEOUT, win_listener.accept())
        .await
        .expect("Windows AF_HYPERV listener accept timed out")
        .expect("Windows AF_HYPERV listener accept failed");
    let mut tls_server = timeout(
        TLS_IO_TIMEOUT,
        tokio_rustls::TlsAcceptor::from(server_config).accept(raw_server_stream),
    )
    .await
    .expect("WSL2 -> Windows pinned-key TLS 1.3 handshake timed out")
    .expect("WSL2 -> Windows pinned-key TLS 1.3 handshake failed");
    assert_eq!(
        tls_server.get_ref().1.protocol_version(),
        Some(ProtocolVersion::TLSv1_3),
        "WSL2 -> Windows must negotiate TLS 1.3"
    );

    timeout(TLS_IO_TIMEOUT, async {
        let mut incoming = [0u8; 15];
        tls_server.read_exact(&mut incoming).await?;
        assert_eq!(&incoming, b"wsl-to-win-rev\n");
        tls_server.write_all(b"win-to-wsl-rev\n").await?;
        tls_server.flush().await?;
        let _ = tls_server.shutdown().await;
        Ok::<(), io::Error>(())
    })
    .await
    .expect("WSL2 -> Windows TLS exchange timed out")
    .expect("WSL2 -> Windows TLS exchange failed");

    let status = timeout(WSL_OP_TIMEOUT, helper.wait())
        .await
        .expect("WSL2 helper did not exit promptly")
        .expect("wait on WSL2 helper");
    let stderr_text = stderr_task.await.unwrap_or_default();
    assert!(
        status.success(),
        "WSL2 AF_VSOCK helper exited with {status}:\n{stderr_text}"
    );
}

/// Real `CREATE_NO_WINDOW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` keepalive
/// anchor holding a WSL2 distro awake past WSL2's 15-second
/// `instanceIdleTimeout` and terminating cleanly as soon as the Job Object
/// handle is dropped.
#[tokio::test]
#[ignore = "requires Windows with Store/MSI WSL2 and an installed WSL2 distro; holds distro awake for ~18s; run with `cargo nextest run --run-ignored only -E 'test(wsl_live)'`"]
async fn wsl_live_create_no_window_job_object_keepalive_past_idle_timeout() {
    let host = platform_wsl_host(LIVE_CHANNEL);
    let distro = select_live_wsl2_distro(host.as_ref()).await;

    // Stage a tiny self-deleting POSIX keepalive script in /tmp so the test
    // exercises `WindowsWslHost::spawn_anchor` (`CREATE_NO_WINDOW` +
    // `KillOnCloseJob`) without requiring `shaman` to be pre-installed in WSL2.
    let create_script = concat!(
        "set -eu\n",
        "p=\"$(mktemp /tmp/shaman-wsl-live-keep.XXXXXX)\"\n",
        "printf '#!/bin/sh\\nrm -f \"$0\"\\nexec sleep 300\\n' > \"$p\"\n",
        "chmod 755 \"$p\"\n",
        "printf '%s\\n' \"$p\"\n",
    );
    let staged = timeout(
        WSL_OP_TIMEOUT,
        host.run_command(WslCommand::exec(&distro.name, "sh", ["-c", create_script])),
    )
    .await
    .expect("creating temporary WSL2 keepalive script timed out")
    .expect("failed to create temporary WSL2 keepalive script");
    assert!(
        staged.success(),
        "failed to create temporary keepalive script in `{}` (exit {:?}): {}",
        distro.name,
        staged.exit_code,
        decode_wsl_output(&staged.stderr).trim()
    );
    let script_path = decode_wsl_output(&staged.stdout).trim().to_owned();
    assert!(
        script_path.starts_with("/tmp/shaman-wsl-live-keep."),
        "unexpected temporary script path: `{script_path}`"
    );

    let mut anchor = timeout(
        WSL_OP_TIMEOUT,
        host.spawn_anchor(&distro.name, &script_path, LIVE_CHANNEL),
    )
    .await
    .expect("spawning WSL2 keepalive anchor timed out")
    .expect("failed to spawn WSL2 keepalive anchor");

    // Wait for the distro to report Running via zero-wake `--list --running --quiet`.
    let start_deadline = Instant::now() + WSL_OP_TIMEOUT;
    loop {
        let running = timeout(WSL_OP_TIMEOUT, host.list_running_distros())
            .await
            .expect("list_running_distros timed out")
            .expect("list_running_distros failed");
        if running.iter().any(|name| name == &distro.name) {
            break;
        }
        assert!(
            Instant::now() < start_deadline,
            "WSL2 distro `{}` did not enter Running state after spawning keepalive anchor",
            distro.name
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    // Hold the anchor past WSL2's 15-second `instanceIdleTimeout`, verifying
    // via zero-wake `--list --running --quiet` that the distro stays awake and
    // the anchor stays alive the entire time.
    let hold_start = Instant::now();
    while hold_start.elapsed() < IDLE_TIMEOUT_HOLD {
        tokio::time::sleep(IDLE_POLL_INTERVAL).await;
        match anchor.exited.try_recv() {
            Err(TryRecvError::Empty) => {}
            Ok(exit) => panic!(
                "WSL2 keepalive anchor exited prematurely after {:?}: {exit:?}",
                hold_start.elapsed()
            ),
            Err(TryRecvError::Closed) => panic!(
                "WSL2 keepalive anchor exit channel closed prematurely after {:?}",
                hold_start.elapsed()
            ),
        }
        let running = timeout(WSL_OP_TIMEOUT, host.list_running_distros())
            .await
            .expect("list_running_distros timed out during keepalive hold")
            .expect("list_running_distros failed during keepalive hold");
        assert!(
            running.iter().any(|name| name == &distro.name),
            "WSL2 distro `{}` stopped before idle-timeout hold elapsed ({:?}); running: {running:?}",
            distro.name,
            hold_start.elapsed()
        );
    }

    // Drop the sole `WindowsWslHost` reference while keeping `anchor.handle`
    // alive so `WindowsWslHost::drop` closes the `KillOnCloseJob` handle
    // directly (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), terminating `wsl.exe`
    // immediately without waiting for the 300s sleep.
    assert_eq!(
        Arc::strong_count(&host),
        1,
        "test must hold the sole WindowsWslHost reference before testing Job Object drop"
    );
    let dropped_at = Instant::now();
    drop(host);

    let exit = timeout(JOB_DROP_TIMEOUT, &mut anchor.exited)
        .await
        .expect("JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE did not terminate wsl.exe promptly on drop")
        .expect("anchor exit notification channel dropped unexpectedly");
    assert!(
        matches!(exit, WslAnchorExit::Abrupt { .. }),
        "expected Job Object drop to terminate wsl.exe as WslAnchorExit::Abrupt, got {exit:?}"
    );
    assert!(
        dropped_at.elapsed() < JOB_DROP_TIMEOUT,
        "wsl.exe did not exit promptly after Job Object drop ({:?})",
        dropped_at.elapsed()
    );
    drop(anchor.handle);
}
