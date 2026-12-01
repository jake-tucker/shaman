//! Taking a Provider away while the Server runs (ADR-0091): refused while any
//! Session on it is Working, so no Turn is cut short under its user and no
//! process is ended while it still holds files, as Windows would refuse
//! deleting. A definition by hand is taken away through its Setting, and an
//! install or a Provider found on this machine through the registry; both ask
//! here, so the rule is one.

use crate::{
    protocol::{ProviderId, ProviderSource},
    provider::ProviderRegistry,
    sessions::SessionStore,
};

/// A Provider's removal refused, since a Session on it is Working.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ProviderWorking {
    pub(crate) provider: ProviderId,
}

/// Where a Provider's removal is judged, and made, against the Sessions on it.
#[derive(Clone)]
pub(crate) struct ProviderRemovals {
    registry: ProviderRegistry,
    sessions: SessionStore,
}

impl ProviderRemovals {
    pub(crate) fn new(registry: ProviderRegistry, sessions: SessionStore) -> Self {
        Self { registry, sessions }
    }

    /// Refuses taking away what `source` offers of `provider` where that would
    /// retire the runtime it runs on while a Session on it is Working. Taking
    /// away an offer another shadows retires nothing, and is never refused.
    ///
    /// Judged before the change is made rather than with it, for a definition
    /// by hand, which is written to the Config Document in between. That is
    /// safe: a Prompt admitted after the judgement begins its Turn on the
    /// runtime it finds, and that Turn drains there as one at work on any
    /// retired runtime does, so nothing is cut short; the runtime stops once it
    /// has settled.
    pub(crate) fn refusal(
        &self,
        source: ProviderSource,
        provider: &ProviderId,
    ) -> Result<(), ProviderWorking> {
        if self.registry.withdrawal_retires(source, provider)
            && self.sessions.works_on_provider(provider)
        {
            return Err(ProviderWorking {
                provider: provider.clone(),
            });
        }
        Ok(())
    }

    /// Withdraws what `source`, the ACP Registry or this machine, offers of
    /// `provider`, unless a Session on it is Working and the withdrawal would
    /// retire the runtime it runs on. Judged and made under the Session
    /// store's lock, so no Prompt is admitted between the two.
    #[allow(
        dead_code,
        reason = "an ACP Registry uninstall and the loopback provider routes withdraw through \
                  this; until they land only tests do"
    )]
    pub(crate) fn withdraw_unless_working(
        &self,
        source: ProviderSource,
        provider: &ProviderId,
    ) -> Result<(), ProviderWorking> {
        let withdrawn = self.sessions.while_none_works_on(provider, || {
            self.registry.withdraw(source, provider);
        });
        if withdrawn.is_some() || self.registry.withdraw_retiring_nothing(source, provider) {
            return Ok(());
        }
        Err(ProviderWorking {
            provider: provider.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ProviderRemovals, ProviderWorking};
    use crate::{
        protocol::{
            AgentSelection, CreateSessionRequest, ExecutionDirectory, InitialPrompt, ModelId,
            PromptId, ProviderId, ProviderSource,
        },
        provider::{AcpProvider, ProviderRegistry},
        sessions::SessionStore,
        storage::{StorageRepository, StorageWriter},
    };

    fn gemini() -> ProviderId {
        ProviderId::new("gemini")
    }

    fn offered(source: ProviderSource) -> AcpProvider {
        AcpProvider::new(gemini(), source, "Gemini CLI", format!("gemini-{source:?}"))
    }

    async fn store(data_dir: &std::path::Path) -> (StorageWriter, SessionStore) {
        let repository = StorageRepository::open(data_dir).await.unwrap();
        let (writer, sink) = StorageWriter::spawn(repository);
        let store = SessionStore::new(Default::default(), sink, Vec::new(), Default::default());
        (writer, store)
    }

    #[tokio::test]
    async fn a_withdrawal_retiring_a_provider_waits_for_its_working_sessions_and_no_other() {
        let data_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let registry = ProviderRegistry::new(Vec::new());
        registry.offer(offered(ProviderSource::AutoDetected));
        registry.offer(offered(ProviderSource::Registry));
        let (_writer, sessions) = store(data_dir.path()).await;
        sessions
            .create(CreateSessionRequest {
                session_id: None,
                preparation_id: None,
                agent_selection: Some(AgentSelection {
                    provider: gemini(),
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
        assert!(sessions.works_on_provider(&gemini()));
        let removals = ProviderRemovals::new(registry.clone(), sessions);
        let working = Err(ProviderWorking { provider: gemini() });

        assert_eq!(
            removals.refusal(ProviderSource::Registry, &gemini()),
            working
        );
        assert_eq!(
            removals.withdraw_unless_working(ProviderSource::Registry, &gemini()),
            working
        );
        assert_eq!(
            registry.runtime(&gemini()).unwrap().source(),
            ProviderSource::Registry,
            "nothing was withdrawn"
        );
        // What is shadowed retires nothing, and goes.
        assert_eq!(
            removals.withdraw_unless_working(ProviderSource::AutoDetected, &gemini()),
            Ok(())
        );
        assert!(!registry.withdrawal_retires(ProviderSource::AutoDetected, &gemini()));

        // With no Session on it Working, it goes.
        let idle_data = tempfile::tempdir().unwrap();
        let (_idle_writer, idle) = store(idle_data.path()).await;
        let removals = ProviderRemovals::new(registry.clone(), idle);
        assert_eq!(
            removals.withdraw_unless_working(ProviderSource::Registry, &gemini()),
            Ok(())
        );
        assert!(registry.runtime(&gemini()).is_none());
    }
}
