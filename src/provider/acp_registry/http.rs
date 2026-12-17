//! The one HTTP client everything read from the ACP Registry, and every archive installed from
//! it, is fetched with. It goes over HTTPS alone, a redirect included, so nothing installed is
//! read off the network in the clear; a test's fixtures on loopback are the one exception.
//! The client is built the first time it is wanted rather than as the Server starts, since
//! building one reads the system's proxy settings, which can take most of a second.

use std::sync::Arc;

use reqwest::Url;

/// How many redirects one fetch follows.
const MOST_REDIRECTS: usize = 10;

#[derive(Clone)]
pub(crate) struct RegistryHttp {
    inner: Arc<Inner>,
}

struct Inner {
    /// Whether plain HTTP to a loopback address is admitted, and the system's proxies skipped,
    /// for a test's fixtures.
    loopback_fixtures: bool,
    client: tokio::sync::OnceCell<reqwest::Client>,
}

impl RegistryHttp {
    pub(crate) fn new() -> Self {
        Self::built(false)
    }

    /// A client that also fetches over plain HTTP from loopback, and skips the system's
    /// proxies, for a test's fixture server. Nothing but a test builds one.
    pub(crate) fn for_loopback_fixtures() -> Self {
        Self::built(true)
    }

    fn built(loopback_fixtures: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                loopback_fixtures,
                client: tokio::sync::OnceCell::new(),
            }),
        }
    }

    /// Whether `url` may be fetched: over HTTPS, or over HTTP from loopback for a test.
    pub(crate) fn admits(&self, url: &Url) -> bool {
        crate::outbound_tls::admits_outbound_url(url, self.inner.loopback_fixtures)
    }

    pub(crate) async fn client(&self) -> Result<&reqwest::Client, String> {
        let loopback_fixtures = self.inner.loopback_fixtures;
        self.inner
            .client
            .get_or_try_init(|| async move {
                tokio::task::spawn_blocking(move || {
                    crate::outbound_tls::build_outbound_http_client(
                        "the ACP Registry",
                        loopback_fixtures,
                        MOST_REDIRECTS,
                        None,
                        None,
                    )
                })
                .await
                .map_err(|error| error.to_string())?
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Url;

    use crate::outbound_tls::admits_outbound_url as admits;

    #[test]
    fn https_alone_is_admitted_but_loopback_for_a_test() {
        let url = |text: &str| Url::parse(text).unwrap();
        assert!(admits(&url("https://cdn.example.test/a.tar.gz"), false));
        assert!(!admits(&url("http://cdn.example.test/a.tar.gz"), false));
        assert!(!admits(&url("http://127.0.0.1:9/a.tar.gz"), false));
        assert!(!admits(&url("ftp://cdn.example.test/a.tar.gz"), false));
        assert!(!admits(&url("file:///etc/passwd"), true));
        assert!(admits(&url("http://127.0.0.1:9/a.tar.gz"), true));
        assert!(admits(&url("http://[::1]:9/a.tar.gz"), true));
        assert!(admits(&url("http://localhost:9/a.tar.gz"), true));
        assert!(!admits(&url("http://cdn.example.test/a.tar.gz"), true));
    }
}
