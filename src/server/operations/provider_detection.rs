//! Keeping the ACP Providers found on this machine in step with what is installed on it
//! (ADR-0091). The machine is looked at as the Server starts and again whenever a Client reads
//! the Providers it could host, each time without starting anything
//! ([`crate::provider::detection`]): a Provider found is offered to the registry, disabled until
//! the user enables it, and one found no longer is withdrawn, unless a Session on it is Working,
//! when it stays until a later look finds it idle.

use std::{collections::BTreeSet, sync::Arc};

use tokio::sync::Mutex;

use super::ProviderRemovals;
use crate::{
    protocol::{ProviderId, ProviderSource},
    provider::{AcpProvider, ProviderRegistry, detection::Machine},
};

/// What finds the ACP Providers installed on one machine, and offers them to the registry.
#[derive(Clone)]
pub(crate) struct ProviderDetection {
    machine: Arc<Machine>,
    registry: ProviderRegistry,
    /// What the last look offered, by ID. Held across a whole look, so two never interleave.
    offered: Arc<Mutex<BTreeSet<ProviderId>>>,
}

impl ProviderDetection {
    pub(crate) fn new(machine: Machine, registry: ProviderRegistry) -> Self {
        Self {
            machine: Arc::new(machine),
            registry,
            offered: Arc::default(),
        }
    }

    /// Looks at the machine again: offers every Provider found, in place of what was found of it
    /// before, and withdraws through `removals` each found before and no longer.
    pub(crate) async fn rescan(&self, removals: &ProviderRemovals) {
        let mut offered = self.offered.lock().await;
        let machine = self.machine.clone();
        let found = match tokio::task::spawn_blocking(move || machine.detect()).await {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!("could not look for ACP providers on this machine: {error}");
                return;
            }
        };
        self.settle(&mut offered, found, removals);
    }

    fn settle(
        &self,
        offered: &mut BTreeSet<ProviderId>,
        found: Vec<AcpProvider>,
        removals: &ProviderRemovals,
    ) {
        let found_now: BTreeSet<ProviderId> =
            found.iter().map(|provider| provider.id().clone()).collect();
        for provider in found {
            // One found as it was before launches as it did, so offering it again keeps the very
            // runtime it runs on.
            self.registry.offer(provider);
        }
        let gone: Vec<ProviderId> = offered.difference(&found_now).cloned().collect();
        *offered = found_now;
        for provider in gone {
            match removals.withdraw_unless_working(ProviderSource::AutoDetected, &provider) {
                Ok(()) => tracing::info!(%provider, "an ACP provider found before is gone"),
                // Still offered, so a later look withdraws it once its Session settles.
                Err(_) => {
                    offered.insert(provider);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::ProviderDetection;
    use crate::{
        protocol::{
            AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId,
            PromptId, ProviderId, ProviderSource,
        },
        provider::{
            ProviderRegistry,
            detection::{Machine, Platform},
        },
        server::operations::ProviderRemovals,
        sessions::SessionStore,
        storage::{StorageRepository, StorageWriter},
    };

    fn install(directory: &Path, name: &str) {
        let path = directory.join(name);
        fs::write(&path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn machine(bin: &Path) -> Machine {
        Machine::bare(Platform::Unix).with_path(std::env::join_paths([bin]).unwrap())
    }

    async fn store(data_dir: &Path) -> (StorageWriter, SessionStore) {
        let repository = StorageRepository::open(data_dir).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), sink, Vec::new(), Default::default());
        (writer, store)
    }

    fn hosted(registry: &ProviderRegistry) -> Vec<(String, ProviderSource)> {
        registry
            .hosted()
            .iter()
            .map(|runtime| (runtime.provider_id().to_string(), runtime.source()))
            .collect()
    }

    #[tokio::test]
    async fn a_look_offers_what_is_installed_and_withdraws_what_is_gone() {
        let data_dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (_writer, sessions) = store(data_dir.path()).await;
        let registry = ProviderRegistry::new(Vec::new());
        let removals = ProviderRemovals::new(registry.clone(), sessions);
        let detection = ProviderDetection::new(machine(bin.path()), registry.clone());

        detection.rescan(&removals).await;
        assert!(registry.hosted().is_empty());

        install(bin.path(), "gemini");
        install(bin.path(), "opencode");
        detection.rescan(&removals).await;
        assert_eq!(
            hosted(&registry),
            [
                ("gemini".to_owned(), ProviderSource::AutoDetected),
                ("opencode".to_owned(), ProviderSource::AutoDetected),
            ]
        );

        let gemini = registry.runtime(&ProviderId::new("gemini")).unwrap();
        let unchanged = registry.hosted();
        detection.rescan(&removals).await;
        assert!(
            registry.hosted().is(&unchanged),
            "a look finding what it found before changes nothing"
        );
        assert!(registry.hosted().runs_on(&gemini));

        fs::remove_file(bin.path().join("gemini")).unwrap();
        detection.rescan(&removals).await;
        assert_eq!(
            hosted(&registry),
            [("opencode".to_owned(), ProviderSource::AutoDetected)]
        );
    }

    #[tokio::test]
    async fn a_look_leaves_an_install_shadowing_what_is_gone_in_place() {
        let data_dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (_writer, sessions) = store(data_dir.path()).await;
        let registry = ProviderRegistry::new(Vec::new());
        let removals = ProviderRemovals::new(registry.clone(), sessions);
        let detection = ProviderDetection::new(machine(bin.path()), registry.clone());
        install(bin.path(), "goose");
        detection.rescan(&removals).await;
        registry.offer(crate::provider::AcpProvider::new(
            ProviderId::new("goose"),
            ProviderSource::Registry,
            "goose",
            "goose-installed",
        ));

        fs::remove_file(bin.path().join("goose")).unwrap();
        detection.rescan(&removals).await;
        assert_eq!(
            hosted(&registry),
            [("goose".to_owned(), ProviderSource::Registry)]
        );
    }

    #[tokio::test]
    async fn a_provider_gone_while_a_session_on_it_works_stays_until_none_does() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (_writer, sessions) = store(data_dir.path()).await;
        let registry = ProviderRegistry::new(Vec::new());
        let removals = ProviderRemovals::new(registry.clone(), sessions.clone());
        let detection = ProviderDetection::new(machine(bin.path()), registry.clone());
        install(bin.path(), "gemini");
        detection.rescan(&removals).await;
        let gemini = ProviderId::new("gemini");
        sessions
            .create(CreateSessionRequest {
                session_id: None,
                preparation_id: None,
                agent_selection: Some(AgentSelection {
                    provider: gemini.clone(),
                    model: ModelId::new("default"),
                    options: Vec::new(),
                }),
                execution_directory: ExecutionDirectory {
                    path: workspace.path().to_owned(),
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
        assert!(sessions.works_on_provider(&gemini));

        fs::remove_file(bin.path().join("gemini")).unwrap();
        detection.rescan(&removals).await;
        assert!(
            registry.runtime(&gemini).is_some(),
            "a Working Session's Provider is not taken away under it"
        );

        // Once no Session on it is Working, the next look takes it away.
        let idle_data = tempfile::tempdir().unwrap();
        let (_idle_writer, idle) = store(idle_data.path()).await;
        detection
            .rescan(&ProviderRemovals::new(registry.clone(), idle))
            .await;
        assert!(registry.runtime(&gemini).is_none());
    }
}
