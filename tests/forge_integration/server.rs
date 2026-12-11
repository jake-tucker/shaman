//! A Server's Forge routes: the redacted standing any reader may have, and
//! the administration of its Forge Hosts its own Clients alone have — a
//! token checked live before it is saved, and never written to a Config
//! Document, answered by a route, said in an error, or logged.

use std::{
    path::Path,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use shaman::{
    forge::ForgeAccess,
    protocol::{ForgeAdministration, ForgeHostDiagnostics, ForgeStatus, ForgeStorageTier},
    server::{RunningServer, ServerConfig, ServerTimings},
};

use super::fixture::access_to;
use crate::support::{
    fake_github::{FakeGithub, FakeResponse, Flavor},
    loopback_client,
};

/// A Server reaching its Forge Hosts as `access` says, on directories of its
/// own.
pub struct Started {
    pub server: RunningServer,
    pub state: tempfile::TempDir,
    pub config: tempfile::TempDir,
}

impl Started {
    pub async fn new(channel: &str, access: ForgeAccess) -> Self {
        let state = tempfile::tempdir().unwrap();
        let config_root = tempfile::tempdir().unwrap();
        let config = ServerConfig::new(state.path(), channel.to_owned())
            .unwrap()
            .with_config_dir(config_root.path());
        let timings = ServerTimings {
            shutdown_grace: Duration::from_millis(5),
            ..ServerTimings::default()
        }
        .with_forge(access);
        let server = shaman::server::spawn_with_timings(config, timings)
            .await
            .expect("spawn the Server");
        Self {
            server,
            state,
            config: config_root,
        }
    }

    pub async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> reqwest::Response {
        let descriptor = self.server.descriptor();
        let mut request = loopback_client()
            .request(method, format!("{}{path}", descriptor.base_url))
            .bearer_auth(&descriptor.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.expect("ask the Server")
    }

    pub async fn shutdown(self) {
        self.server.shutdown().await.expect("shut down the Server");
    }
}

/// What the Servers of a test write to the Log, as it reads it.
#[derive(Clone, Default)]
pub(super) struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    /// Everything logged in this process from here on, whichever thread logs
    /// it: a saved token is kept and read back on threads of their own. A
    /// process has one Log, so tests run in one share it.
    pub(super) fn begin() -> Self {
        static LOG: OnceLock<Captured> = OnceLock::new();
        LOG.get_or_init(|| {
            let captured = Self::default();
            let writer = captured.clone();
            tracing::subscriber::set_global_default(
                tracing_subscriber::fmt()
                    .with_writer(move || writer.clone())
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .finish(),
            )
            .expect("nothing else captures this process's Log");
            captured
        })
        .clone()
    }

    /// What was logged, having heard a thread apart from the test's own: the
    /// one a token was saved on says where it is kept.
    pub(super) fn text(&self) -> String {
        let logged = String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned();
        assert!(
            logged.contains("in a private file, as"),
            "the threads that keep a token are not heard"
        );
        logged
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Every file under `root` holding `secret`, by its path.
pub(super) fn files_holding(root: &Path, secret: &str) -> Vec<String> {
    let mut holding = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if std::fs::read(&path)
                .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(secret))
            {
                holding.push(path.display().to_string());
            }
        }
    }
    holding
}

#[tokio::test]
async fn the_status_any_reader_has_names_whom_each_host_authenticates_and_nothing_of_how() {
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    let started = Started::new(
        "forge-status",
        access_to(&fake, &[("GH_TOKEN", "ghp_status_secret")]),
    )
    .await;
    let answer = started.ask(Method::GET, "/v1/forge/status", None).await;
    assert_eq!(answer.status(), StatusCode::OK);
    let body = answer.text().await.unwrap();
    for leak in ["ghp_status_secret", "environment", "auth_source", "token"] {
        assert!(!body.contains(leak), "the status says {leak:?}: {body}");
    }
    let status: ForgeStatus = serde_json::from_str(&body).unwrap();
    let dotcom = &status.hosts[0];
    assert_eq!(dotcom.host, "github.com");
    assert!(dotcom.enabled && dotcom.authenticated);
    assert_eq!(dotcom.viewer_login.as_deref(), Some("octocat"));
    assert_eq!(dotcom.rate_limited_until, None);
    started.shutdown().await;
}

#[tokio::test]
async fn a_token_is_checked_saved_and_kept_out_of_documents_answers_errors_and_logs() {
    let captured = Captured::begin();
    const SAVED: &str = "ghp_saved_secret_0123456789abcdef";
    const REFUSED: &str = "ghp_refused_secret_0123456789abcdef";
    let fake = FakeGithub::start(Flavor::DotCom).await;
    fake.on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    )
    .on(Method::GET, "/user", FakeResponse::bad_credentials())
    .on(
        Method::GET,
        "/user",
        FakeResponse::json(json!({ "login": "octocat" })),
    );
    let started = Started::new("forge-token-hygiene", access_to(&fake, &[])).await;

    // A token is checked live, and saved once the host takes it.
    let checked = started
        .ask(
            Method::POST,
            "/v1/forge/hosts/github.com/token/check",
            Some(json!({ "token": SAVED })),
        )
        .await;
    assert_eq!(checked.status(), StatusCode::OK);
    assert_eq!(checked.json::<Value>().await.unwrap()["login"], "octocat");

    // A token the host refuses is never saved, nor said back.
    let refused = started
        .ask(
            Method::PUT,
            "/v1/forge/hosts/github.com/token",
            Some(json!({ "token": REFUSED })),
        )
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_GATEWAY);
    let error = refused.text().await.unwrap();
    assert!(!error.contains(REFUSED), "{error}");
    let error: Value = serde_json::from_str(&error).unwrap();
    assert_eq!(error["code"], "forge_unavailable");
    assert_eq!(error["forge"]["kind"], "unauthenticated");

    let saved = started
        .ask(
            Method::PUT,
            "/v1/forge/hosts/github.com/token",
            Some(json!({ "token": SAVED })),
        )
        .await;
    assert_eq!(saved.status(), StatusCode::OK);
    let saved = saved.text().await.unwrap();
    assert!(!saved.contains(SAVED), "{saved}");
    let saved: ForgeHostDiagnostics = serde_json::from_str(&saved).unwrap();
    assert!(saved.status.authenticated);
    let record = saved.saved_token.expect("the token is saved");
    // A test build keeps its secrets in private files alone.
    assert_eq!(record.storage_tier, ForgeStorageTier::PrivateFile);
    assert_eq!(record.hint, "ghp_…cdef");
    assert_eq!(record.login.as_deref(), Some("octocat"));

    // Configuring the host writes its configuration, and nothing secret.
    let configured = started
        .ask(
            Method::PUT,
            "/v1/forge/hosts/github.com",
            Some(json!({ "preferredUser": "octocat", "sshAliases": ["gh-work"] })),
        )
        .await;
    assert_eq!(configured.status(), StatusCode::OK);
    let document = std::fs::read_to_string(started.config.path().join("shaman.jsonc")).unwrap();
    let pinned =
        jsonc_parser::parse_to_serde_value::<Value>(&document, &Default::default()).unwrap();
    assert_eq!(
        pinned["forge"]["hosts"]["github.com"],
        json!({ "preferredUser": "octocat", "sshAliases": ["gh-work"] })
    );
    // The Settings snapshot every Client is sent, as a change answers it.
    let settings = started
        .ask(
            Method::POST,
            "/v1/settings",
            Some(json!({ "setting": "server_description", "value": "forge test" })),
        )
        .await;
    assert_eq!(settings.status(), StatusCode::OK);
    let settings = settings.text().await.unwrap();
    assert!(settings.contains("gh-work"), "{settings}");

    let listed: ForgeAdministration = started
        .ask(Method::GET, "/v1/forge/hosts", None)
        .await
        .json()
        .await
        .unwrap();
    let dotcom = &listed.hosts[0];
    assert!(dotcom.configured);
    assert_eq!(dotcom.config.ssh_aliases, ["gh-work"]);
    assert_eq!(
        dotcom.auth_source,
        Some(shaman::protocol::ForgeAuthSource::Settings)
    );

    // The token is in its private file, and nowhere else a Server writes.
    for root in [started.state.path(), started.config.path()] {
        let holding = files_holding(root, SAVED);
        assert!(
            holding
                .iter()
                .all(|path| path.contains("ai.shaman.github-token")),
            "{holding:?}"
        );
        assert!(files_holding(root, REFUSED).is_empty());
    }
    assert_eq!(
        files_holding(started.state.path(), SAVED).len(),
        1,
        "the token is kept once"
    );
    for answer in [settings.as_str(), &document] {
        assert!(!answer.contains(SAVED) && !answer.contains(REFUSED));
    }

    // Removing the token forgets it; removing the host takes it out of the
    // document.
    let removed = started
        .ask(Method::DELETE, "/v1/forge/hosts/github.com/token", None)
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    assert!(files_holding(started.state.path(), SAVED).is_empty());
    let removed = started
        .ask(Method::DELETE, "/v1/forge/hosts/github.com", None)
        .await;
    assert_eq!(removed.status(), StatusCode::NO_CONTENT);
    let document = std::fs::read_to_string(started.config.path().join("shaman.jsonc")).unwrap();
    assert!(!document.contains("gh-work"), "{document}");
    let rechecked: ForgeHostDiagnostics = started
        .ask(Method::POST, "/v1/forge/hosts/github.com/recheck", None)
        .await
        .json()
        .await
        .unwrap();
    assert!(!rechecked.configured);
    assert!(rechecked.saved_token.is_none());

    // A host that is no bare host name is refused.
    let invalid = started
        .ask(
            Method::PUT,
            "/v1/forge/hosts/evil.example%40github.com",
            Some(json!({})),
        )
        .await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    started.shutdown().await;
    let logged = captured.text();
    assert!(!logged.contains(SAVED), "the Log holds the saved token");
    assert!(!logged.contains(REFUSED), "the Log holds the refused token");
}
