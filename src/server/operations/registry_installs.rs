//! The ACP Registry as the Server's operations reach it: browsing it, and
//! installing, updating and uninstalling the Providers installed from it.
//! Browsing and updating are [`AcpInstalls`]' alone; installing and
//! uninstalling are decided here, since each also edits the Config Document,
//! and uninstalling takes the Provider away from the Sessions on it.

use crate::{
    protocol::{
        AcpProviderPin, ProviderId, ProviderSource, RegistryInstall, RegistryInstallRequest,
        SettingMutation,
    },
    provider::{AcpInstalls, InstallRefusal, Updated},
    settings::SettingsMutationError,
};

use super::SessionOperations;

/// Why an install or uninstall from the ACP Registry was refused, or did not
/// finish.
#[derive(Debug)]
pub(crate) enum RegistryRefusal {
    /// What is installed refused it.
    Installs(InstallRefusal),
    /// A Session on the Provider is Working, so it is not uninstalled.
    Working { provider: ProviderId },
    /// The install changed, but its `enabled` pin could not be changed in the
    /// Config Document to match.
    Settings(SettingsMutationError),
}

impl std::fmt::Display for RegistryRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Installs(refusal) => refusal.fmt(formatter),
            Self::Working { provider } => write!(
                formatter,
                "a session of {provider} is working; uninstall it once that has finished"
            ),
            Self::Settings(error) => write!(
                formatter,
                "it was changed, but Shaman's settings could not be updated to match: {error}"
            ),
        }
    }
}

impl SessionOperations {
    /// The ACP Registry and what this machine installed from it.
    pub(crate) fn acp_installs(&self) -> &AcpInstalls {
        &self.acp_installs
    }

    /// Installs `provider` from the ACP Registry and turns it on: a
    /// `provider.<id>.enabled: false` pin is taken out of the Config Document,
    /// since installing is the user's word that they want it.
    pub(crate) async fn install_registry_provider(
        &self,
        provider: &ProviderId,
        request: RegistryInstallRequest,
    ) -> Result<RegistryInstall, RegistryRefusal> {
        let installed = self
            .acp_installs
            .install(provider, request)
            .await
            .map_err(RegistryRefusal::Installs)?;
        let pinned_off = self
            .settings
            .borrow()
            .settings
            .acp_provider(provider)
            .and_then(|pinned| pinned.enabled)
            == Some(false);
        if pinned_off {
            self.pin_enabled(provider, None).await?;
        }
        Ok(installed)
    }

    /// Updates `provider` to what the ACP Registry offers now, through the
    /// channel `request` names, else the one it was installed through,
    /// beside how many of its Sessions finish their Turn on the version it
    /// replaced.
    pub(crate) async fn update_registry_provider(
        &self,
        provider: &ProviderId,
        request: RegistryInstallRequest,
    ) -> Result<(Updated, u32), InstallRefusal> {
        let before = self.registry.runtime(provider);
        let updated = self.acp_installs.update(provider, request).await?;
        let draining = match updated {
            Updated::Changed(_) => self.draining_from(provider, before.as_ref()),
            Updated::UpToDate(_) => 0,
        };
        Ok((updated, draining))
    }

    /// Uninstalls `provider`, installed from the ACP Registry, unless a Session
    /// on it is Working: it is withdrawn, so a Session idle on it lets its
    /// process go and whatever another source offers under its ID runs in its
    /// place; its record goes, and every version nothing runs from; and where
    /// nothing defines it by hand, its `provider.<id>.enabled` pin is taken out
    /// of the Config Document, so uninstalling never leaves the same ID found
    /// on `PATH` switched on unasked. Its other pins, and the Sessions it ran,
    /// stay.
    ///
    /// A pin turning it on goes before it is withdrawn, so what runs in its
    /// place is never hosted switched on even for a moment — the install, on
    /// unless pinned off, runs on as it was meanwhile — and is put back where
    /// a Working Session refuses the withdrawal: a Session found Working
    /// before the pin goes refuses it with the Config Document untouched, and
    /// only one whose Prompt is admitted in between sees the pin put back. A
    /// pin turning it off goes only once it is withdrawn, since without it the
    /// install would come on.
    pub(crate) async fn uninstall_registry_provider(
        &self,
        provider: &ProviderId,
    ) -> Result<(), RegistryRefusal> {
        let held = self
            .acp_installs
            .hold(provider)
            .map_err(RegistryRefusal::Installs)?;
        if !self.acp_installs.is_installed(provider) {
            return Err(RegistryRefusal::Installs(InstallRefusal::NotInstalled {
                provider: provider.clone(),
            }));
        }
        let enabled_pin = self
            .settings
            .borrow()
            .settings
            .acp_provider(provider)
            .filter(|pinned| pinned.launch.is_none())
            .and_then(|pinned| pinned.enabled);
        self.provider_removals
            .refusal(ProviderSource::Registry, provider)
            .map_err(|working| RegistryRefusal::Working {
                provider: working.provider,
            })?;
        if enabled_pin == Some(true) {
            self.pin_enabled(provider, None).await?;
        }
        if let Err(working) = self
            .provider_removals
            .withdraw_unless_working(ProviderSource::Registry, provider)
        {
            if enabled_pin == Some(true)
                && let Err(error) = self.pin_enabled(provider, Some(true)).await
            {
                tracing::warn!(
                    %provider,
                    "could not put back the pin turning on a Provider left installed: {error}"
                );
            }
            return Err(RegistryRefusal::Working {
                provider: working.provider,
            });
        }
        self.acp_installs
            .forget(&held)
            .await
            .map_err(RegistryRefusal::Installs)?;
        drop(held);
        if enabled_pin == Some(false) {
            self.pin_enabled(provider, None).await?;
        }
        Ok(())
    }

    /// Pins `provider.<id>.enabled` to `enabled`, or takes the pin out where
    /// that is `None`.
    async fn pin_enabled(
        &self,
        provider: &ProviderId,
        enabled: Option<bool>,
    ) -> Result<(), RegistryRefusal> {
        self.change_setting(SettingMutation::ProviderAcp {
            provider: provider.clone(),
            pin: AcpProviderPin::Enabled(enabled),
        })
        .await
        .map(drop)
        .map_err(RegistryRefusal::Settings)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tokio::time::{Duration, timeout};

    use super::RegistryRefusal;
    use crate::provider::InstallRefusal;
    use crate::{
        protocol::{
            AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId,
            PromptId, ProviderId,
        },
        server::{RunningServer, ServerConfig, ServerTimings},
    };

    const DEADLINE: Duration = Duration::from_secs(20);

    /// An absolute command for a definition by hand, as each platform spells one.
    const MANUAL_COMMAND: &str = if cfg!(windows) {
        "C:\\manual\\bin\\acp.exe"
    } else {
        "/opt/manual/bin/acp"
    };

    /// A package install as `acp-providers.json` records it.
    fn package(name: &str) -> Value {
        json!({
            "name": name, "version": "1.0.0",
            "installed": { "channel": "npx", "package": format!("{name}@1.0.0") },
        })
    }

    /// An unpacked install as `acp-providers.json` records it, whose directory the Server keeps
    /// for as long as it is installed. A package has none, so one found is swept as it starts.
    fn unpacked(name: &str) -> Value {
        json!({
            "name": name, "version": "1.0.0",
            "installed": { "channel": "binary", "executable": "acp", "checksum_verified": true },
        })
    }

    struct Home {
        state: tempfile::TempDir,
        config: tempfile::TempDir,
        workspace: tempfile::TempDir,
    }

    impl Home {
        /// A Server's directories, with `installs` recorded installed and `document` as its
        /// `shaman.jsonc`.
        fn new(installs: Value, document: Value) -> (Self, ServerConfig) {
            let home = Self {
                state: tempfile::tempdir().unwrap(),
                config: tempfile::tempdir().unwrap(),
                workspace: tempfile::tempdir().unwrap(),
            };
            let config = ServerConfig::new(home.state.path(), "registry-installs")
                .unwrap()
                .with_config_dir(home.config.path());
            std::fs::create_dir_all(config.data_dir()).unwrap();
            std::fs::write(
                config.data_dir().join("acp-providers.json"),
                json!({ "providers": installs }).to_string(),
            )
            .unwrap();
            for (id, version) in [("tool", "1.0.0"), ("busy", "1.0.0")] {
                std::fs::create_dir_all(
                    config
                        .data_dir()
                        .join("acp-providers")
                        .join(id)
                        .join(version),
                )
                .unwrap();
            }
            std::fs::write(home.document_path(), document.to_string()).unwrap();
            (home, config)
        }

        fn document_path(&self) -> std::path::PathBuf {
            self.config
                .path()
                .join(crate::settings::PRIMARY_CONFIG_FILE)
        }

        fn document(&self) -> Value {
            let text = std::fs::read_to_string(self.document_path()).unwrap();
            jsonc_parser::parse_to_serde_value::<Value>(&text, &Default::default()).unwrap()
        }
    }

    async fn spawn(config: ServerConfig) -> RunningServer {
        spawn_with(config, ServerTimings::default()).await
    }

    async fn spawn_with(config: ServerConfig, timings: ServerTimings) -> RunningServer {
        timeout(
            DEADLINE,
            crate::server::spawn_with_providers_and_timings(config, Vec::new(), timings),
        )
        .await
        .expect("the Server starts in time")
        .expect("the Server starts")
    }

    fn id(id: &str) -> ProviderId {
        ProviderId::new(id.to_owned())
    }

    #[tokio::test]
    async fn uninstalling_refuses_while_working_and_otherwise_forgets_the_install_and_its_pin() {
        let (home, config) = Home::new(
            json!({ "tool": unpacked("tool"), "busy": unpacked("busy"), "manual": package("manual") }),
            json!({ "provider": {
                "tool": { "enabled": true, "displayName": "My tool", "permissions": "dontAsk" },
                "busy": { "enabled": true },
                "manual": { "enabled": true, "acp": { "command": MANUAL_COMMAND } },
            } }),
        );
        let data_dir = config.data_dir().to_owned();
        let server = spawn(config).await;
        let operations = server.operations();
        let hosted = operations
            .registry
            .hosted()
            .iter()
            .map(|runtime| runtime.provider_id().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            hosted,
            ["busy", "manual", "tool"],
            "every install is offered at start"
        );

        // A Session of `busy` is Working.
        operations
            .sessions
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
                session_id: None,
                preparation_id: None,
                agent_selection: Some(AgentSelection {
                    provider: id("busy"),
                    model: ModelId::new("default"),
                    options: Vec::new(),
                }),
                execution_directory: ExecutionDirectory {
                    path: home.workspace.path().to_owned(),
                },
                prompt: InitialPrompt {
                    id: PromptId::new(),
                    text: "Work on this".to_owned(),
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap();
        let written = std::fs::read_to_string(home.document_path()).unwrap();
        let refused = operations.uninstall_registry_provider(&id("busy")).await;
        assert!(
            matches!(refused, Err(RegistryRefusal::Working { .. })),
            "{refused:?}"
        );
        assert!(operations.acp_installs().is_installed(&id("busy")));
        assert!(operations.registry.runtime(&id("busy")).is_some());
        assert!(data_dir.join("acp-providers").join("busy").exists());
        assert_eq!(home.document()["provider"]["busy"]["enabled"], true);
        assert_eq!(
            std::fs::read_to_string(home.document_path()).unwrap(),
            written,
            "a refusal found before the pin goes leaves the Config Document untouched"
        );

        operations
            .uninstall_registry_provider(&id("tool"))
            .await
            .unwrap();
        assert!(!operations.acp_installs().is_installed(&id("tool")));
        assert!(operations.registry.runtime(&id("tool")).is_none());
        assert!(!data_dir.join("acp-providers").join("tool").exists());
        let recorded: Value =
            serde_json::from_slice(&std::fs::read(data_dir.join("acp-providers.json")).unwrap())
                .unwrap();
        assert!(recorded["providers"].get("tool").is_none());
        assert_eq!(
            home.document()["provider"]["tool"],
            json!({ "displayName": "My tool", "permissions": "dontAsk" }),
            "only the enabled pin goes"
        );

        // A definition by hand keeps the pin, and runs in place of the install.
        operations
            .uninstall_registry_provider(&id("manual"))
            .await
            .unwrap();
        assert_eq!(home.document()["provider"]["manual"]["enabled"], true);
        assert_eq!(
            operations.registry.runtime(&id("manual")).unwrap().source(),
            crate::protocol::ProviderSource::Manual
        );

        let refused = operations.uninstall_registry_provider(&id("tool")).await;
        assert!(
            matches!(
                refused,
                Err(RegistryRefusal::Installs(
                    InstallRefusal::NotInstalled { .. }
                ))
            ),
            "{refused:?}"
        );
        timeout(DEADLINE, server.shutdown())
            .await
            .expect("the Server stops in time")
            .expect("the Server stops");
    }

    /// Uninstalling a Provider pinned on, where the same ID is found on `PATH`, never hosts the
    /// one found switched on, even for a moment: the pin goes before the install is withdrawn.
    #[tokio::test]
    async fn uninstalling_never_hosts_the_same_id_found_on_path_switched_on() {
        let (_home, config) = Home::new(
            json!({ "tool": package("tool") }),
            json!({ "provider": { "tool": { "enabled": true } } }),
        );
        let server = spawn(config).await;
        let operations = server.operations();
        operations.registry.offer(crate::provider::AcpProvider::new(
            id("tool"),
            crate::protocol::ProviderSource::AutoDetected,
            "Tool",
            "tool",
        ));
        assert_eq!(
            operations.registry.runtime(&id("tool")).unwrap().source(),
            crate::protocol::ProviderSource::Registry,
            "the install shadows what was found"
        );

        // Every Provider hosted as the registry changes, under the Settings then in force.
        let surprised = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut hosted = operations.registry.subscribe();
        let watching = tokio::spawn({
            let surprised = surprised.clone();
            let settings = operations.settings.clone();
            async move {
                while hosted.changed().await.is_ok() {
                    let found_on =
                        hosted
                            .borrow_and_update()
                            .get(&id("tool"))
                            .is_some_and(|runtime| {
                                runtime.source() == crate::protocol::ProviderSource::AutoDetected
                                    && runtime.is_enabled(&settings.borrow().settings)
                            });
                    if found_on {
                        surprised.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
        });

        operations
            .uninstall_registry_provider(&id("tool"))
            .await
            .unwrap();
        tokio::task::yield_now().await;

        let runtime = operations.registry.runtime(&id("tool")).unwrap();
        assert_eq!(
            runtime.source(),
            crate::protocol::ProviderSource::AutoDetected
        );
        assert!(!runtime.is_enabled(&operations.settings.borrow().settings));
        assert!(
            !surprised.load(std::sync::atomic::Ordering::SeqCst),
            "what was found was hosted switched on"
        );
        watching.abort();
        timeout(DEADLINE, server.shutdown())
            .await
            .expect("the Server stops in time")
            .expect("the Server stops");
    }

    /// Serves `manifest` as the ACP Registry's, on loopback, answering its base URL.
    async fn serve_manifest(manifest: Value) -> String {
        let app = axum::Router::new().route(
            "/registry.json",
            axum::routing::get(move || {
                let manifest = manifest.clone();
                async move { axum::Json(manifest) }
            }),
        );
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        base
    }

    #[tokio::test]
    async fn installing_turns_on_a_provider_the_user_pinned_off() {
        let base = serve_manifest(json!({ "version": "1.0.0", "agents": [{
            "id": "gemini", "name": "Gemini CLI", "version": "0.71.1", "description": "d",
            "distribution": { "npx": { "package": "@google/gemini-cli@0.71.1", "args": ["--acp"] } },
        }] }))
        .await;
        let (home, config) = Home::new(
            json!({}),
            json!({ "provider": { "gemini": { "enabled": false, "displayName": "Gemini" } } }),
        );
        let timings = ServerTimings::default().with_acp_registry(
            crate::provider::AcpRegistryAccess::default()
                .for_loopback_fixtures()
                .with_registry_urls(
                    format!("{base}/registry.json"),
                    format!("{base}/quarantine.json"),
                )
                .with_toolchain_lookup(std::sync::Arc::new(|_| true)),
        );
        let server = spawn_with(config, timings).await;
        let operations = server.operations();
        let installed = operations
            .install_registry_provider(&id("gemini"), Default::default())
            .await
            .unwrap();
        assert_eq!(installed.version, "0.71.1");
        assert_eq!(
            home.document()["provider"]["gemini"],
            json!({ "displayName": "Gemini" }),
            "only the pin turning it off goes"
        );
        let settings = operations.settings.borrow().settings.clone();
        let runtime = operations.registry.runtime(&id("gemini")).unwrap();
        assert!(runtime.is_enabled(&settings));
        timeout(DEADLINE, server.shutdown())
            .await
            .expect("the Server stops in time")
            .expect("the Server stops");
    }
}
