//! TLS configuration for outbound HTTPS requests from the Server (the ACP Registry,
//! models.dev pricing, Shaman's releases, and GitHub), trusting what the operating
//! system's trust store trusts so a corporate TLS-inspecting proxy, or a GitHub
//! Enterprise Server signed by a corporate CA, trusted by the machine is trusted by
//! Shaman too.

use std::sync::Arc;

use rustls::{ClientConfig, pki_types::CertificateDer};

/// A `rustls::ClientConfig` verified against the operating system's trust store and
/// negotiating HTTP/1.1. A trust store that cannot be read trusts nothing, so every HTTPS
/// endpoint is refused rather than the Server failing.
pub(crate) fn platform_tls_config(target: &str) -> ClientConfig {
    platform_tls_config_trusting(target, Vec::new())
}

/// [`platform_tls_config`], trusting the CA certificates `extra_roots` besides what the
/// operating system's trust store trusts, on every platform: how a test trusts a CA of
/// its own without touching the machine's trust store. With none, it is
/// [`platform_tls_config`] exactly, the verifier Shaman's own clients use; with some, the
/// verifier differs on Windows, which checks them in a chain engine of their own, so
/// only a test passes any.
pub fn platform_tls_config_trusting(
    target: &str,
    extra_roots: Vec<CertificateDer<'static>>,
) -> ClientConfig {
    use rustls_platform_verifier::Verifier;

    let builder = ClientConfig::builder_with_provider(shaman_tls::https_provider())
        .with_safe_default_protocol_versions()
        .expect("shaman-tls speaks every TLS version rustls deems safe");
    let provider = Arc::clone(builder.crypto_provider());
    let verifier = if extra_roots.is_empty() {
        Verifier::new(provider)
    } else {
        Verifier::new_with_extra_roots(extra_roots, provider)
    };
    let mut tls = match verifier {
        Ok(verifier) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
        Err(error) => {
            tracing::warn!(
                "no HTTPS request to {target} is trusted: the trust store is unreadable: {error}"
            );
            builder
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth()
        }
    };
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    tls
}

/// Whether `error` came of a certificate the TLS handshake refused. The TLS error lies
/// wrapped in I/O errors, whose own `source` passes over what they wrap, so each one is
/// looked inside as well as past.
pub(crate) fn untrusted_certificate(error: &(dyn std::error::Error + 'static)) -> bool {
    if let Some(rustls::Error::InvalidCertificate(_)) = error.downcast_ref::<rustls::Error>() {
        return true;
    }
    let wrapped = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::get_ref);
    if let Some(wrapped) = wrapped
        && untrusted_certificate(wrapped)
    {
        return true;
    }
    error.source().is_some_and(untrusted_certificate)
}

#[cfg(test)]
mod tests {
    use super::untrusted_certificate;

    #[test]
    fn a_refused_certificate_is_told_apart_however_deeply_it_is_wrapped() {
        let refused = std::io::Error::other(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer),
        ));
        assert!(untrusted_certificate(&refused));
        assert!(!untrusted_certificate(&std::io::Error::other(
            "connection refused"
        )));
        assert!(!untrusted_certificate(&std::io::Error::other(
            rustls::Error::HandshakeNotComplete
        )));
    }
}
