//! The ACP Registry as the Server's operations reach it: browsing it, and
//! installing, updating and uninstalling the Providers installed from it.
//! Browsing, installing and updating are [`AcpInstalls`]' alone; uninstalling
//! is decided here, since it also takes the Provider away from the Sessions on
//! it and edits the Config Document.

use crate::{
    protocol::{AcpProviderPin, ProviderId, ProviderSource, SettingMutation},
    provider::{AcpInstalls, InstallRefusal},
    settings::SettingsMutationError,
};

use super::SessionOperations;

/// Why an uninstall was refused.
#[allow(
    dead_code,
    reason = "the loopback provider routes (#930) browse, install, update and uninstall through \
              these; until they land only tests do"
)]
#[derive(Debug)]
pub(crate) enum UninstallRefusal {
    /// Another install, update or uninstall of the Provider is under way.
    Busy { provider: ProviderId },
    /// The Provider is not installed from the Registry.
    NotInstalled { provider: ProviderId },
    /// A Session on the Provider is Working.
    Working { provider: ProviderId },
    /// What is installed could not be forgotten.
    Installs(InstallRefusal),
    /// The install is gone, but its `enabled` pin could not be taken out of the
    /// Config Document.
    Settings(SettingsMutationError),
}

impl std::fmt::Display for UninstallRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { provider } => InstallRefusal::Busy {
                provider: provider.clone(),
            }
            .fmt(formatter),
            Self::NotInstalled { provider } => InstallRefusal::NotInstalled {
                provider: provider.clone(),
            }
            .fmt(formatter),
            Self::Working { provider } => write!(
                formatter,
                "a session of {provider} is working; uninstall it once that has finished"
            ),
            Self::Installs(refusal) => refusal.fmt(formatter),
            Self::Settings(error) => write!(
                formatter,
                "it was uninstalled, but Shaman's settings could not be updated: {error}"
            ),
        }
    }
}

#[allow(
    dead_code,
    reason = "the loopback provider routes (#930) browse, install, update and uninstall through \
              these; until they land only tests do"
)]
impl SessionOperations {
    /// The ACP Registry and what this machine installed from it.
    pub(crate) fn acp_installs(&self) -> &AcpInstalls {
        &self.acp_installs
    }

    /// Uninstalls `provider`, installed from the ACP Registry, unless a Session
    /// on it is Working: it is withdrawn, so a Session idle on it lets its
    /// process go and whatever another source offers under its ID runs in its
    /// place; its record and its files go; and where nothing defines it by hand,
    /// its `provider.<id>.enabled` pin is taken out of the Config Document, so
    /// uninstalling never leaves the same ID found on `PATH` switched on
    /// unasked. Its other pins, and the Sessions it ran, stay.
    pub(crate) async fn uninstall_registry_provider(
        &self,
        provider: &ProviderId,
    ) -> Result<(), UninstallRefusal> {
        let held = self
            .acp_installs
            .hold(provider)
            .map_err(|_| UninstallRefusal::Busy {
                provider: provider.clone(),
            })?;
        if !self.acp_installs.is_installed(provider) {
            return Err(UninstallRefusal::NotInstalled {
                provider: provider.clone(),
            });
        }
        self.provider_removals
            .withdraw_unless_working(ProviderSource::Registry, provider)
            .map_err(|working| UninstallRefusal::Working {
                provider: working.provider,
            })?;
        self.acp_installs
            .forget(&held)
            .map_err(UninstallRefusal::Installs)?;
        drop(held);
        let pins_enabled_alone = self
            .settings
            .borrow()
            .settings
            .acp_provider(provider)
            .is_some_and(|pinned| pinned.launch.is_none() && pinned.enabled.is_some());
        if pins_enabled_alone {
            self.change_setting(SettingMutation::ProviderAcp {
                provider: provider.clone(),
                pin: AcpProviderPin::Enabled(None),
            })
            .await
            .map_err(UninstallRefusal::Settings)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tokio::time::{Duration, timeout};

    use super::UninstallRefusal;
    use crate::{
        protocol::{
            AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId,
            PromptId, ProviderId,
        },
        server::{RunningServer, ServerConfig, ServerTimings},
    };

    const DEADLINE: Duration = Duration::from_secs(20);

    /// A package install as `acp-providers.json` records it.
    fn package(name: &str) -> Value {
        json!({
            "name": name, "version": "1.0.0", "channel": "npx",
            "command": "npx", "args": ["--yes", format!("{name}@1.0.0")],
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
        timeout(
            DEADLINE,
            crate::server::spawn_with_providers_and_timings(
                config,
                Vec::new(),
                ServerTimings::default(),
            ),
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
            json!({ "tool": package("tool"), "busy": package("busy"), "manual": package("manual") }),
            json!({ "provider": {
                "tool": { "enabled": true, "displayName": "My tool", "permissions": "dontAsk" },
                "busy": { "enabled": true },
                "manual": { "enabled": true, "acp": { "command": "/opt/manual/bin/acp" } },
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
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap();
        let refused = operations.uninstall_registry_provider(&id("busy")).await;
        assert!(
            matches!(refused, Err(UninstallRefusal::Working { .. })),
            "{refused:?}"
        );
        assert!(operations.acp_installs().is_installed(&id("busy")));
        assert!(operations.registry.runtime(&id("busy")).is_some());
        assert!(data_dir.join("acp-providers").join("busy").exists());
        assert_eq!(home.document()["provider"]["busy"]["enabled"], true);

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
            matches!(refused, Err(UninstallRefusal::NotInstalled { .. })),
            "{refused:?}"
        );
        timeout(DEADLINE, server.shutdown())
            .await
            .expect("the Server stops in time")
            .expect("the Server stops");
    }
}
