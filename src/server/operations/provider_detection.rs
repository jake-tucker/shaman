//! Keeping the ACP Providers found on this machine in step with what is installed on it
//! (ADR-0091). The machine is looked at once the Server starts, and again whenever
//! [`super::SessionOperations::rescan_detected_providers`] asks, each time without starting
//! anything ([`crate::provider::detection`]).
//!
//! A Provider found is offered to the registry, disabled until the user enables it. One found no
//! longer is withdrawn where the user has not enabled it, unless a Session on it is Working, when
//! it stays until a later look finds it idle. One the user has enabled stays offered, so it says it
//! is not installed, and what fixes that, where the user expects to find it.
//!
//! Each look runs on a thread of its own and is waited on for a bounded time, so a `PATH`
//! directory on a mount gone quiet holds up neither the Server nor a read of its Providers, nor
//! keeps the runtime from stopping. A look still unanswered is waited on again by the next rather
//! than begun once more, so a stuck one never piles up threads.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use tokio::sync::{Mutex, oneshot, watch};

use super::ProviderRemovals;
use crate::{
    protocol::{ProviderId, ProviderSource, SettingsSnapshot},
    provider::{AcpProvider, ProviderRegistry, detection::Machine},
};

/// One look at the machine: what is installed on it.
type Look = Arc<dyn Fn() -> Vec<AcpProvider> + Send + Sync>;

/// What finds the ACP Providers installed on one machine, and offers them to the registry.
#[derive(Clone)]
pub(crate) struct ProviderDetection {
    look: Look,
    registry: ProviderRegistry,
    removals: ProviderRemovals,
    settings: watch::Receiver<SettingsSnapshot>,
    /// The longest a look is waited on before what was found before stands.
    timeout: Duration,
    /// Held across a whole look, so two never interleave.
    looks: Arc<Mutex<Looks>>,
}

#[derive(Default)]
struct Looks {
    /// What the last look offered, and still stands offered, by ID.
    offered: BTreeSet<ProviderId>,
    /// A look begun that has not answered yet.
    pending: Option<oneshot::Receiver<Vec<AcpProvider>>>,
}

impl ProviderDetection {
    /// Finds what is installed on `machine`, enabled or not as `settings` say, withdrawing what
    /// is gone through `removals`, and waiting `timeout` on each look.
    pub(crate) fn new(
        machine: Machine,
        registry: ProviderRegistry,
        removals: ProviderRemovals,
        settings: watch::Receiver<SettingsSnapshot>,
        timeout: Duration,
    ) -> Self {
        Self::looking_with(
            Arc::new(move || machine.detect()),
            registry,
            removals,
            settings,
            timeout,
        )
    }

    fn looking_with(
        look: Look,
        registry: ProviderRegistry,
        removals: ProviderRemovals,
        settings: watch::Receiver<SettingsSnapshot>,
        timeout: Duration,
    ) -> Self {
        Self {
            look,
            registry,
            removals,
            settings,
            timeout,
            looks: Arc::default(),
        }
    }

    /// Looks at the machine again: offers every Provider found, in place of what was found of it
    /// before, and withdraws each found before and no longer that the user has not enabled.
    pub(crate) async fn rescan(&self) {
        let mut looks = self.looks.lock().await;
        let mut answer = match looks.pending.take() {
            Some(answer) => answer,
            None => match self.begin_look() {
                Some(answer) => answer,
                None => return,
            },
        };
        match tokio::time::timeout(self.timeout, &mut answer).await {
            Ok(Ok(found)) => self.settle(&mut looks.offered, found),
            Ok(Err(_)) => {
                tracing::warn!("a look for ACP providers on this machine ended without answering");
            }
            Err(_) => {
                tracing::warn!(
                    "a look for ACP providers on this machine took longer than {:?}; what was \
                     found before stands",
                    self.timeout
                );
                looks.pending = Some(answer);
            }
        }
    }

    /// Begins a look on a thread of its own, rather than the runtime's blocking pool, which the
    /// runtime waits on as it stops.
    fn begin_look(&self) -> Option<oneshot::Receiver<Vec<AcpProvider>>> {
        let (answer, answered) = oneshot::channel();
        let look = self.look.clone();
        let begun = std::thread::Builder::new()
            .name("shaman-acp-detection".to_owned())
            .spawn(move || {
                let _ = answer.send(look());
            });
        match begun {
            Ok(_) => Some(answered),
            Err(error) => {
                tracing::warn!("could not begin a look for ACP providers on this machine: {error}");
                None
            }
        }
    }

    fn settle(&self, offered: &mut BTreeSet<ProviderId>, found: Vec<AcpProvider>) {
        let found_now: BTreeSet<ProviderId> =
            found.iter().map(|provider| provider.id().clone()).collect();
        for provider in found {
            // One found as it was before launches as it did, so offering it again keeps the very
            // runtime it runs on.
            self.registry.offer(provider);
        }
        let gone: Vec<ProviderId> = offered.difference(&found_now).cloned().collect();
        *offered = found_now;
        let settings = self.settings.borrow().settings.clone();
        for provider in gone {
            if settings.provider_enabled(&provider, ProviderSource::AutoDetected) {
                // Still offered as it was found, so it says it is not installed.
                offered.insert(provider);
                continue;
            }
            match self
                .removals
                .withdraw_unless_working(ProviderSource::AutoDetected, &provider)
            {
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
    use std::{
        fs,
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use tokio::sync::watch;

    use super::ProviderDetection;
    use crate::{
        protocol::{
            AcpProviderSettings, AgentSelection, CreateSessionRequest, ExecutionDirectory,
            InitialPrompt, ModelId, PromptId, ProviderId, ProviderSource, ProviderUnavailability,
            SettingsSnapshot,
        },
        provider::{
            AcpProvider, ProviderRegistry,
            detection::{Machine, Platform},
        },
        server::operations::ProviderRemovals,
        sessions::{DeliveredTurnStatus, ProviderTurnOutcome, SessionStore, StoreOutcome},
        storage::{StorageRepository, StorageWriter},
    };

    const TIMEOUT: Duration = Duration::from_secs(5);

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

    /// Settings enabling each of `providers`.
    fn enabling(providers: &[&str]) -> SettingsSnapshot {
        let mut snapshot = SettingsSnapshot::default();
        for provider in providers {
            snapshot.settings.provider.acp.insert(
                ProviderId::new(*provider),
                AcpProviderSettings {
                    enabled: Some(true),
                    ..Default::default()
                },
            );
        }
        snapshot
    }

    /// A look at the machine under `bin`, by a detection holding a fresh registry.
    struct Detecting {
        _data_dir: tempfile::TempDir,
        bin: tempfile::TempDir,
        _writer: StorageWriter,
        sessions: SessionStore,
        registry: ProviderRegistry,
        settings: watch::Sender<SettingsSnapshot>,
        detection: ProviderDetection,
    }

    async fn detecting() -> Detecting {
        let data_dir = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let (writer, sessions) = store(data_dir.path()).await;
        let registry = ProviderRegistry::new(Vec::new());
        let settings = watch::channel(SettingsSnapshot::default()).0;
        let detection = ProviderDetection::new(
            machine(bin.path()),
            registry.clone(),
            ProviderRemovals::new(registry.clone(), sessions.clone()),
            settings.subscribe(),
            TIMEOUT,
        );
        Detecting {
            _data_dir: data_dir,
            bin,
            _writer: writer,
            sessions,
            registry,
            settings,
            detection,
        }
    }

    #[tokio::test]
    async fn a_look_offers_what_is_installed_and_withdraws_what_is_gone() {
        let detecting = detecting().await;
        let registry = &detecting.registry;

        detecting.detection.rescan().await;
        assert!(registry.hosted().is_empty());

        install(detecting.bin.path(), "gemini");
        install(detecting.bin.path(), "opencode");
        detecting.detection.rescan().await;
        assert_eq!(
            hosted(registry),
            [
                ("gemini".to_owned(), ProviderSource::AutoDetected),
                ("opencode".to_owned(), ProviderSource::AutoDetected),
            ]
        );

        let gemini = registry.runtime(&ProviderId::new("gemini")).unwrap();
        let unchanged = registry.hosted();
        detecting.detection.rescan().await;
        assert!(
            registry.hosted().is(&unchanged),
            "a look finding what it found before changes nothing"
        );
        assert!(registry.hosted().runs_on(&gemini));

        fs::remove_file(detecting.bin.path().join("gemini")).unwrap();
        detecting.detection.rescan().await;
        assert_eq!(
            hosted(registry),
            [("opencode".to_owned(), ProviderSource::AutoDetected)]
        );
    }

    #[tokio::test]
    async fn an_enabled_provider_gone_stays_to_say_it_is_not_installed_until_disabled() {
        let detecting = detecting().await;
        let opencode = ProviderId::new("opencode");
        install(detecting.bin.path(), "opencode");
        detecting.settings.send_replace(enabling(&["opencode"]));
        detecting.detection.rescan().await;

        fs::remove_file(detecting.bin.path().join("opencode")).unwrap();
        detecting.detection.rescan().await;
        let runtime = detecting
            .registry
            .runtime(&opencode)
            .expect("an enabled provider gone is still offered");
        let Err(failure) = runtime.list_models().await else {
            panic!("a provider gone has no Models to list");
        };
        let (reason, fix) = failure.unavailability_with_fix().expect("it says why");
        assert_eq!(reason, ProviderUnavailability::NotInstalled);
        assert_eq!(
            fix,
            "install OpenCode again, or turn it off in Shaman's settings"
        );

        detecting.settings.send_replace(SettingsSnapshot::default());
        detecting.detection.rescan().await;
        assert!(
            detecting.registry.runtime(&opencode).is_none(),
            "once turned off, the next look withdraws it"
        );
    }

    #[tokio::test]
    async fn a_look_leaves_an_install_shadowing_what_is_gone_in_place() {
        let detecting = detecting().await;
        install(detecting.bin.path(), "goose");
        detecting.detection.rescan().await;
        detecting.registry.offer(AcpProvider::new(
            ProviderId::new("goose"),
            ProviderSource::Registry,
            "goose",
            "goose-installed",
        ));

        fs::remove_file(detecting.bin.path().join("goose")).unwrap();
        detecting.detection.rescan().await;
        assert_eq!(
            hosted(&detecting.registry),
            [("goose".to_owned(), ProviderSource::Registry)]
        );
    }

    #[tokio::test]
    async fn a_provider_gone_while_a_session_on_it_works_stays_until_it_settles() {
        let detecting = detecting().await;
        let workspace = tempfile::tempdir().unwrap();
        install(detecting.bin.path(), "gemini");
        detecting.detection.rescan().await;
        let gemini = ProviderId::new("gemini");
        let StoreOutcome::Created(session) = detecting
            .sessions
            .create(CreateSessionRequest {
                linked_issues: Vec::new(),
                linked_pull_requests: Vec::new(),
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
                    references: Vec::new(),
                    skill_invocations: Vec::new(),
                    attachments: Vec::new(),
                },
                approval_posture: None,
            })
            .unwrap()
        else {
            panic!("the Session is new");
        };
        assert!(detecting.sessions.works_on_provider(&gemini));

        fs::remove_file(detecting.bin.path().join("gemini")).unwrap();
        detecting.detection.rescan().await;
        assert!(
            detecting.registry.runtime(&gemini).is_some(),
            "a Working Session's Provider is not taken away under it"
        );

        let session_id = session.session.id;
        let turn = detecting
            .sessions
            .deliver_prompt(
                session_id,
                session.prompts[0].id,
                None,
                DeliveredTurnStatus::Active,
            )
            .unwrap()
            .expect("its Prompt begins a Turn")
            .turn_id;
        detecting
            .sessions
            .finish_provider_turn(
                session_id,
                turn,
                ProviderTurnOutcome::Completed {
                    trailing_output: Default::default(),
                },
            )
            .unwrap();
        assert!(!detecting.sessions.works_on_provider(&gemini));
        detecting.detection.rescan().await;
        assert!(detecting.registry.runtime(&gemini).is_none());
    }

    #[tokio::test]
    async fn a_look_that_does_not_answer_holds_nothing_up_and_is_waited_on_again() {
        let data_dir = tempfile::tempdir().unwrap();
        let (_writer, sessions) = store(data_dir.path()).await;
        let registry = ProviderRegistry::new(Vec::new());
        let begun = Arc::new(AtomicUsize::new(0));
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Arc::new(Mutex::new(released));
        let look = {
            let begun = begun.clone();
            Arc::new(move || {
                begun.fetch_add(1, Ordering::SeqCst);
                released.lock().unwrap().recv().unwrap();
                vec![AcpProvider::new(
                    ProviderId::new("gemini"),
                    ProviderSource::AutoDetected,
                    "Gemini CLI",
                    "gemini",
                )]
            })
        };
        let detection = ProviderDetection::looking_with(
            look,
            registry.clone(),
            ProviderRemovals::new(registry.clone(), sessions),
            watch::channel(SettingsSnapshot::default()).1,
            Duration::from_millis(20),
        );

        detection.rescan().await;
        detection.rescan().await;
        assert!(registry.hosted().is_empty(), "nothing has been found yet");
        assert_eq!(
            begun.load(Ordering::SeqCst),
            1,
            "a look unanswered is waited on again rather than begun once more"
        );

        release.send(()).unwrap();
        tokio::time::timeout(TIMEOUT, async {
            while registry.hosted().is_empty() {
                detection.rescan().await;
            }
        })
        .await
        .expect("the look answers once released");
        assert_eq!(begun.load(Ordering::SeqCst), 1);
    }
}
