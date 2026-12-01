use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::{AcpRuntimeFactory, ProviderRegistry, same_runtime};
use crate::{
    protocol::{
        AcpEnv, AcpLaunch, AcpProviderSettings, AgentSelection, EffectiveSettings, ProviderId,
        ProviderKind, ProviderSource,
    },
    provider::{
        AcpProvider, ErrandFuture, ProviderErrand, ProviderError, ProviderFuture,
        ProviderModelDiscovery, ProviderRuntime, ProviderSessionConnection, ProviderSessionRequest,
    },
};

/// A runtime standing in for one an ACP Provider runs on, which says what it was launched as.
struct Launched {
    provider: AcpProvider,
    shutdowns: Arc<AtomicUsize>,
}

impl ProviderRuntime for Launched {
    fn provider_id(&self) -> ProviderId {
        self.provider.id().clone()
    }

    fn display_name(&self) -> &str {
        self.provider.display_name()
    }

    fn kind(&self) -> ProviderKind {
        ProviderKind::Acp
    }

    fn source(&self) -> ProviderSource {
        self.provider.source()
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
        self.shutdowns.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
}

/// A fixed runtime, standing in for a Native Provider.
struct Fixed(&'static str);

impl ProviderRuntime for Fixed {
    fn provider_id(&self) -> ProviderId {
        ProviderId::new(self.0)
    }

    fn display_name(&self) -> &str {
        self.0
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

/// A registry over `fixed` whose ACP runtimes say what they were launched as, beside every
/// launch it made and how many times a retired runtime was stopped.
fn registry(
    fixed: &[&'static str],
) -> (
    ProviderRegistry,
    Arc<Mutex<Vec<AcpProvider>>>,
    Arc<AtomicUsize>,
) {
    let launches = Arc::new(Mutex::new(Vec::new()));
    let shutdowns = Arc::new(AtomicUsize::new(0));
    let factory: AcpRuntimeFactory = {
        let launches = launches.clone();
        let shutdowns = shutdowns.clone();
        Arc::new(move |provider: AcpProvider| {
            launches.lock().unwrap().push(provider.clone());
            Arc::new(Launched {
                provider,
                shutdowns: shutdowns.clone(),
            }) as Arc<dyn ProviderRuntime>
        })
    };
    let fixed = fixed
        .iter()
        .map(|id| Arc::new(Fixed(id)) as Arc<dyn ProviderRuntime>)
        .collect();
    (
        ProviderRegistry::launching_acp_with(fixed, factory),
        launches,
        shutdowns,
    )
}

fn id(id: &str) -> ProviderId {
    ProviderId::new(id)
}

fn from(source: ProviderSource, provider: &str, name: &str) -> AcpProvider {
    AcpProvider::new(
        id(provider),
        source,
        name,
        format!("{provider}-from-{source:?}"),
    )
}

/// The absolute path a command lives at on this platform.
fn absolute(command: &str) -> String {
    let root = if cfg!(windows) { r"C:\bin" } else { "/usr/bin" };
    Path::new(root).join(command).display().to_string()
}

/// Settings defining each of `manual` by hand and pinning each of `names`.
fn settings(manual: &[&str], names: &[(&str, &str)]) -> EffectiveSettings {
    let mut settings = EffectiveSettings::default();
    for provider in manual {
        settings
            .provider
            .acp
            .entry(id(provider))
            .or_insert_with(AcpProviderSettings::default)
            .launch = Some(AcpLaunch {
            command: absolute(provider),
            args: vec!["--acp".to_owned()],
            env: AcpEnv::new(BTreeMap::from([("TOKEN".to_owned(), "secret".to_owned())])),
        });
    }
    for (provider, name) in names {
        settings
            .provider
            .acp
            .entry(id(provider))
            .or_insert_with(AcpProviderSettings::default)
            .display_name = Some((*name).to_owned());
    }
    settings
}

fn listed(registry: &ProviderRegistry) -> Vec<String> {
    registry
        .hosted()
        .iter()
        .map(|runtime| runtime.provider_id().to_string())
        .collect()
}

#[test]
fn fixed_providers_list_first_in_their_order_and_acp_providers_after_by_id() {
    let (registry, _, _) = registry(&["codex", "copilot", "claude"]);
    registry.offer(from(ProviderSource::Registry, "zeta", "Zeta"));
    registry.offer(from(ProviderSource::AutoDetected, "alpha", "Alpha"));
    registry.adopt_settings(&settings(&["mid"], &[]));

    assert_eq!(
        listed(&registry),
        ["codex", "copilot", "claude", "alpha", "mid", "zeta"]
    );
}

#[test]
fn a_definition_by_hand_shadows_a_registry_install_which_shadows_one_detected() {
    let (registry, _, _) = registry(&[]);
    registry.offer(from(
        ProviderSource::AutoDetected,
        "gemini",
        "Gemini (found)",
    ));
    let source = |registry: &ProviderRegistry| registry.runtime(&id("gemini")).unwrap().source();
    assert_eq!(source(&registry), ProviderSource::AutoDetected);

    registry.offer(from(ProviderSource::Registry, "gemini", "Gemini CLI"));
    assert_eq!(source(&registry), ProviderSource::Registry);

    registry.adopt_settings(&settings(&["gemini"], &[]));
    assert_eq!(source(&registry), ProviderSource::Manual);
    assert_eq!(listed(&registry), ["gemini"], "one ID is one Provider");

    // Taking each away lets the one it shadowed run again.
    registry.adopt_settings(&EffectiveSettings::default());
    assert_eq!(source(&registry), ProviderSource::Registry);
    registry.withdraw(ProviderSource::Registry, &id("gemini"));
    assert_eq!(source(&registry), ProviderSource::AutoDetected);
    registry.withdraw(ProviderSource::AutoDetected, &id("gemini"));
    assert!(registry.runtime(&id("gemini")).is_none());
}

#[test]
fn a_display_name_pin_outranks_the_sources_name_which_outranks_the_raw_id() {
    let (registry, _, _) = registry(&[]);
    registry.offer(from(ProviderSource::Registry, "gemini", "Gemini CLI"));
    registry.adopt_settings(&settings(&["my-agent"], &[]));
    let name = |registry: &ProviderRegistry, provider: &str| {
        registry
            .runtime(&id(provider))
            .unwrap()
            .display_name()
            .to_owned()
    };
    assert_eq!(name(&registry, "gemini"), "Gemini CLI");
    assert_eq!(name(&registry, "my-agent"), "my-agent");

    registry.adopt_settings(&settings(
        &["my-agent"],
        &[("gemini", "Gemini"), ("my-agent", "My Agent")],
    ));
    assert_eq!(name(&registry, "gemini"), "Gemini");
    assert_eq!(name(&registry, "my-agent"), "My Agent");
}

#[test]
fn a_definition_by_hand_launches_as_it_says_with_its_command_beneath_home() {
    let (registry, launches, _) = registry(&[]);
    let home = if cfg!(windows) {
        PathBuf::from(r"C:\Users\someone")
    } else {
        PathBuf::from("/home/someone")
    };
    registry.set_home(Some(home.clone()));
    let mut defined = settings(&["my-agent"], &[]);
    let launch = defined
        .provider
        .acp
        .get_mut(&id("my-agent"))
        .unwrap()
        .launch
        .as_mut()
        .unwrap();
    launch.command = "~/bin/my-agent".to_owned();
    registry.adopt_settings(&defined);

    let launched = launches.lock().unwrap().pop().expect("a launch");
    let expected = AcpProvider::new(
        id("my-agent"),
        ProviderSource::Manual,
        "my-agent",
        home.join("bin").join("my-agent"),
    )
    .with_args(["--acp"])
    .with_env([("TOKEN", "secret")])
    .with_install_fix(
        "install it, or correct the command provider.my-agent.acp names in Shaman's settings",
    );
    assert!(launched == expected, "launched as defined: {launched:?}");
}

#[test]
fn a_definition_that_may_not_start_a_provider_and_an_id_none_may_take_are_passed_over() {
    let (registry, launches, _) = registry(&["claude"]);
    let mut defined = settings(&["relative"], &[]);
    defined
        .provider
        .acp
        .get_mut(&id("relative"))
        .unwrap()
        .launch
        .as_mut()
        .unwrap()
        .command = "./my-agent".to_owned();
    registry.adopt_settings(&defined);
    registry.offer(from(ProviderSource::Registry, "codex", "Codex over ACP"));
    registry.offer(from(ProviderSource::Registry, "Not.An.Id", "Bad"));
    registry.offer(from(ProviderSource::Native, "native", "Native"));
    registry.offer(from(
        ProviderSource::Manual,
        "by-hand",
        "Not through the Settings",
    ));

    assert_eq!(listed(&registry), ["claude"]);
    assert!(launches.lock().unwrap().is_empty());
}

#[test]
fn an_offer_under_a_fixed_runtimes_id_leaves_the_fixed_runtime_hosted() {
    let (registry, launches, _) = registry(&["stub"]);
    let fixed = registry.runtime(&id("stub")).unwrap();
    registry.offer(from(ProviderSource::Registry, "stub", "Stub over ACP"));

    assert!(same_runtime(
        &registry.runtime(&id("stub")).unwrap(),
        &fixed
    ));
    assert!(launches.lock().unwrap().is_empty());
}

#[test]
fn an_unchanged_provider_keeps_its_runtime_and_publishes_nothing() {
    let (registry, launches, _) = registry(&[]);
    registry.adopt_settings(&settings(&["my-agent"], &[]));
    let first = registry.runtime(&id("my-agent")).unwrap();
    let mut changes = registry.subscribe();
    changes.borrow_and_update();

    registry.adopt_settings(&settings(&["my-agent"], &[]));
    registry.offer(from(ProviderSource::AutoDetected, "my-agent", "Shadowed"));

    assert!(same_runtime(
        &registry.runtime(&id("my-agent")).unwrap(),
        &first
    ));
    assert!(!changes.has_changed().unwrap());
    assert_eq!(launches.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_edit_retires_the_runtime_which_is_stopped_once_nothing_holds_it() {
    let (registry, _, shutdowns) = registry(&[]);
    registry.adopt_settings(&settings(&["my-agent"], &[]));
    let before = registry.hosted();
    let held = registry.runtime(&id("my-agent")).unwrap();
    let mut changes = registry.subscribe();
    changes.borrow_and_update();

    registry.adopt_settings(&settings(&["my-agent"], &[("my-agent", "Renamed")]));

    assert!(changes.has_changed().unwrap());
    let now = registry.hosted();
    assert!(!now.is(&before));
    assert!(!now.runs_on(&held), "the old runtime is retired");
    assert!(before.runs_on(&held));
    assert_eq!(now.get(&id("my-agent")).unwrap().display_name(), "Renamed");
    // A Session still on it may run there yet, so a stopping Server stops it too.
    assert_eq!(registry.every_runtime().len(), 2);
    assert_eq!(shutdowns.load(Ordering::SeqCst), 0);

    drop((held, before));
    // The next change lets go of a retired runtime nothing holds.
    registry.offer(from(ProviderSource::Registry, "other", "Other"));
    tokio::task::yield_now().await;
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(registry.every_runtime().len(), 2);
}

#[test]
fn a_removed_provider_is_hosted_no_longer() {
    let (registry, _, _) = registry(&["claude"]);
    registry.adopt_settings(&settings(&["my-agent"], &[]));
    let held = registry.runtime(&id("my-agent")).unwrap();

    registry.adopt_settings(&EffectiveSettings::default());

    assert_eq!(listed(&registry), ["claude"]);
    assert!(!registry.hosted().runs_on(&held));
    assert!(
        registry
            .every_runtime()
            .iter()
            .any(|runtime| same_runtime(runtime, &held))
    );
}
