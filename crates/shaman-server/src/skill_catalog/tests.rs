use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use tokio::sync::watch;

use super::{SkillCatalogError, SkillCatalogService};
use crate::{
    protocol::{
        AgentSelection, ExecutionDirectory, ProviderId, ProviderSource, SettingsSnapshot,
        SkillCatalog, SkillCatalogCapabilities, SkillCatalogRequest, SkillCatalogStatus,
        SkillDescriptor, SkillId,
    },
    provider::{
        AcpProvider, AcpRuntimeFactory, ErrandFuture, ProviderErrand, ProviderError,
        ProviderFuture, ProviderModelDiscovery, ProviderRegistry, ProviderRuntime,
        ProviderSessionConnection, ProviderSessionRequest,
    },
};

const PATIENCE: Duration = Duration::from_secs(10);

/// An ACP Provider's runtime offering one Skill named for the launch it is, which says which
/// runtime a catalog was discovered on, and announcing invalidations when a test says.
struct Skilled {
    provider: AcpProvider,
    launch: usize,
    discoveries: AtomicUsize,
    invalidations: watch::Sender<u64>,
}

impl ProviderRuntime for Skilled {
    fn provider_id(&self) -> ProviderId {
        self.provider.id().clone()
    }

    fn display_name(&self) -> &str {
        self.provider.display_name()
    }

    fn source(&self) -> ProviderSource {
        self.provider.source()
    }

    fn skill_catalog(&self, execution_directory: &Path) -> ProviderFuture<'_, SkillCatalog> {
        self.discoveries.fetch_add(1, Ordering::SeqCst);
        let name = format!("launch-{}", self.launch);
        let catalog = SkillCatalog {
            provider: self.provider_id(),
            execution_directory: ExecutionDirectory {
                path: execution_directory.to_owned(),
            },
            skills: vec![SkillDescriptor {
                id: SkillId::new(name.clone()),
                name,
                description: String::new(),
                scope: None,
            }],
            capabilities: SkillCatalogCapabilities {
                max_distinct_invocations: None,
                supported_deliveries: Vec::new(),
            },
            status: SkillCatalogStatus::Fresh { warning: None },
        };
        Box::pin(async move { Ok(catalog) })
    }

    fn subscribe_skill_catalog_invalidations(&self) -> Option<watch::Receiver<u64>> {
        Some(self.invalidations.subscribe())
    }

    fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
        Box::pin(async { Ok(ProviderModelDiscovery::new(Vec::new())) })
    }

    fn start_session(
        &self,
        _request: ProviderSessionRequest,
    ) -> ProviderFuture<'_, ProviderSessionConnection> {
        Box::pin(async { Err(ProviderError::new("starts no Session")) })
    }

    fn run_errand(&self, _errand: ProviderErrand) -> ErrandFuture<'_> {
        Box::pin(async { Err(ProviderError::new("runs no Errand").into()) })
    }

    fn errand_selection(&self) -> Option<AgentSelection> {
        None
    }

    fn shutdown(&self) -> ProviderFuture<'_, ()> {
        Box::pin(async { Ok(()) })
    }
}

/// A registry whose ACP runtimes are [`Skilled`], beside every one it launched.
fn registry() -> (ProviderRegistry, Arc<Mutex<Vec<Arc<Skilled>>>>) {
    let launched = Arc::new(Mutex::new(Vec::<Arc<Skilled>>::new()));
    let factory: AcpRuntimeFactory = {
        let launched = launched.clone();
        Arc::new(move |provider: AcpProvider| {
            let mut launched = launched.lock().unwrap();
            let runtime = Arc::new(Skilled {
                provider,
                launch: launched.len(),
                discoveries: AtomicUsize::new(0),
                invalidations: watch::channel(0).0,
            });
            launched.push(runtime.clone());
            runtime as Arc<dyn ProviderRuntime>
        })
    };
    (
        ProviderRegistry::launching_acp_with(Vec::new(), factory),
        launched,
    )
}

fn installed(command: &str) -> AcpProvider {
    AcpProvider::new(
        ProviderId::new("gemini"),
        ProviderSource::Registry,
        "Gemini CLI",
        command,
    )
}

fn request(directory: &Path) -> SkillCatalogRequest {
    SkillCatalogRequest {
        provider: ProviderId::new("gemini"),
        execution_directory: ExecutionDirectory {
            path: directory.to_owned(),
        },
    }
}

/// The name of the one Skill the catalog for `directory` offers once it is fresh.
async fn fresh_skill(service: &SkillCatalogService, directory: &Path) -> String {
    let mut updates = service.subscribe();
    let mut catalog = service.list(request(directory)).await.expect("hosted");
    tokio::time::timeout(PATIENCE, async {
        while !matches!(catalog.status, SkillCatalogStatus::Fresh { .. }) {
            catalog = updates.recv().await.expect("updates keep coming");
        }
    })
    .await
    .expect("the catalog is discovered");
    catalog.skills[0].name.clone()
}

/// Waits until `discovered` holds of the catalog for `directory`.
async fn discovered_as(service: &SkillCatalogService, directory: &Path, skill: &str) {
    let mut updates = service.subscribe();
    tokio::time::timeout(PATIENCE, async {
        loop {
            let catalog = service.list(request(directory)).await.expect("hosted");
            if matches!(catalog.status, SkillCatalogStatus::Fresh { .. })
                && catalog.skills[0].name == skill
            {
                return;
            }
            let _ = updates.recv().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the catalog comes to offer {skill}"));
}

#[tokio::test]
async fn skill_catalogs_follow_providers_as_the_registry_attaches_replaces_and_detaches_them() {
    let (registry, launched) = registry();
    let workspace = tempfile::tempdir().expect("a Workspace");
    let directory = workspace
        .path()
        .canonicalize()
        .expect("canonical Workspace");
    let (_settings, settings) = watch::channel(SettingsSnapshot::default());
    let service = SkillCatalogService::new(registry.clone(), settings);
    assert_eq!(
        service.list(request(&directory)).await.unwrap_err(),
        SkillCatalogError::ProviderNotHosted(ProviderId::new("gemini"))
    );

    registry.offer(installed("gemini"));
    assert_eq!(fresh_skill(&service, &directory).await, "launch-0");

    // An update launches the Provider afresh, and what its catalogs offer is
    // discovered again on the new runtime.
    registry.offer(installed("gemini-2"));
    discovered_as(&service, &directory, "launch-1").await;

    // The retired runtime is heard no longer: its invalidations reach nothing.
    let (retired, successor) = {
        let launched = launched.lock().unwrap();
        (launched[0].clone(), launched[1].clone())
    };
    tokio::time::timeout(PATIENCE, async {
        while retired.invalidations.receiver_count() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the retired runtime's invalidations stop being followed");
    let discoveries = successor.discoveries.load(Ordering::SeqCst);
    retired.invalidations.send_modify(|count| *count += 1);
    tokio::task::yield_now().await;
    assert_eq!(successor.discoveries.load(Ordering::SeqCst), discoveries);

    // The successor's own invalidation is followed still.
    successor.invalidations.send_modify(|count| *count += 1);
    tokio::time::timeout(PATIENCE, async {
        while successor.discoveries.load(Ordering::SeqCst) == discoveries {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the hosted runtime's invalidation discovers its catalogs again");

    registry.withdraw(ProviderSource::Registry, &ProviderId::new("gemini"));
    assert_eq!(
        service.list(request(&directory)).await.unwrap_err(),
        SkillCatalogError::ProviderNotHosted(ProviderId::new("gemini"))
    );
}
