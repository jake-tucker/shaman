//! A test CA and leaf certificate for `127.0.0.1` and whatever else a test names,
//! shared by the process-isolated TLS system tests (`relay_system` and
//! `outbound_tls_system`).

use std::sync::Arc;

/// A certificate for `127.0.0.1`, and any name given beside it, issued by a CA of
/// the test's own, and the bundle holding that CA as a trust store would.
pub(crate) struct TrustedCertificate {
    _directory: tempfile::TempDir,
    pub(crate) bundle: std::path::PathBuf,
    chain: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: Vec<u8>,
}

impl TrustedCertificate {
    #[allow(dead_code)]
    pub(crate) fn mint(authority_name: &str) -> Self {
        Self::mint_naming(authority_name, &[])
    }

    /// The same, the certificate naming each of `hosts` too.
    pub(crate) fn mint_naming(authority_name: &str, hosts: &[&str]) -> Self {
        let mut authority = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        authority.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        authority.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        authority
            .distinguished_name
            .push(rcgen::DnType::CommonName, authority_name);
        let authority =
            rcgen::CertifiedIssuer::self_signed(authority, rcgen::KeyPair::generate().unwrap())
                .unwrap();
        let key = rcgen::KeyPair::generate().unwrap();
        let names = std::iter::once("127.0.0.1")
            .chain(hosts.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let certificate = rcgen::CertificateParams::new(names)
            .unwrap()
            .signed_by(&key, &*authority)
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let bundle = directory.path().join("trusted.pem");
        std::fs::write(&bundle, pem("CERTIFICATE", authority.der())).unwrap();
        Self {
            _directory: directory,
            bundle,
            chain: vec![certificate.der().clone(), authority.der().clone()],
            key: key.serialize_der(),
        }
    }

    /// The CA's certificate, to trust beside the machine's trust store.
    #[allow(dead_code)]
    pub(crate) fn authority(&self) -> rustls::pki_types::CertificateDer<'static> {
        self.chain
            .last()
            .expect("the chain ends with its CA")
            .clone()
    }

    /// Writes the certificate's chain and its key to `directory`, in PEM, as
    /// a Relay serving HTTPS itself reads them: the files they are in.
    #[allow(dead_code)]
    pub(crate) fn write(&self, directory: &std::path::Path) -> shaman_relay::TlsFiles {
        let (chain, key) = (directory.join("chain.pem"), directory.join("key.pem"));
        std::fs::write(
            &chain,
            self.chain
                .iter()
                .map(|certificate| pem("CERTIFICATE", certificate))
                .collect::<String>(),
        )
        .unwrap();
        std::fs::write(&key, pem("PRIVATE KEY", &self.key)).unwrap();
        shaman_relay::TlsFiles::new(chain, key)
    }

    /// A TLS acceptor presenting this certificate's chain and key.
    #[allow(dead_code)]
    pub(crate) fn acceptor(&self) -> tokio_rustls::TlsAcceptor {
        let tls = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            self.chain.clone(),
            rustls::pki_types::PrivateKeyDer::Pkcs8(self.key.clone().into()),
        )
        .unwrap();
        tokio_rustls::TlsAcceptor::from(Arc::new(tls))
    }
}

/// `der` in PEM, under `label`.
fn pem(label: &str, der: &[u8]) -> String {
    use base64::Engine as _;

    let encoded = base64::engine::general_purpose::STANDARD.encode(der);
    let lines = encoded
        .as_bytes()
        .chunks(64)
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    format!("-----BEGIN {label}-----\n{lines}\n-----END {label}-----\n")
}
