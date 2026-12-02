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
use tokio::time::{Duration, timeout};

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

/// The names the registry publishes, by ID.
fn names(registry: &ProviderRegistry) -> BTreeMap<String, String> {
    registry
        .hosted()
        .iter_named()
        .map(|(runtime, name)| (runtime.provider_id().to_string(), name.to_owned()))
        .collect()
}

const PATIENCE: Duration = Duration::from_secs(10);

#[test]
fn fixed_providers_list_first_in_their_order_and_acp_providers_after_by_id() {
    let (registry, _, _) = registry(&["codex", "copilot", "claude"]);
    registry.offer(from(ProviderSource::Registry, "zeta", "Zeta"));
    registry.offer(from(ProviderSource::AutoDetected, "alpha", "Alpha"));
    registry.adopt_settings(&settings(&["mid"], &[]), None);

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

    registry.adopt_settings(&settings(&["gemini"], &[]), None);
    assert_eq!(source(&registry), ProviderSource::Manual);
    assert_eq!(listed(&registry), ["gemini"], "one ID is one Provider");

    // Taking each away lets the one it shadowed run again.
    registry.adopt_settings(&EffectiveSettings::default(), None);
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
    registry.adopt_settings(&settings(&["my-agent"], &[]), None);
    assert_eq!(names(&registry)["gemini"], "Gemini CLI");
    assert_eq!(names(&registry)["my-agent"], "my-agent");

    registry.adopt_settings(
        &settings(
            &["my-agent"],
            &[("gemini", "Gemini"), ("my-agent", "My Agent")],
        ),
        None,
    );
    assert_eq!(names(&registry)["gemini"], "Gemini");
    assert_eq!(names(&registry)["my-agent"], "My Agent");
}

#[test]
fn a_definition_by_hand_shadowing_an_install_keeps_the_installs_name() {
    let (registry, _, _) = registry(&[]);
    registry.offer(from(
        ProviderSource::AutoDetected,
        "gemini",
        "Gemini (found)",
    ));
    registry.offer(from(ProviderSource::Registry, "gemini", "Gemini CLI"));
    registry.adopt_settings(&settings(&["gemini"], &[]), None);
    assert_eq!(
        registry.runtime(&id("gemini")).unwrap().source(),
        ProviderSource::Manual
    );
    assert_eq!(names(&registry)["gemini"], "Gemini CLI");

    registry.withdraw(ProviderSource::Registry, &id("gemini"));
    assert_eq!(
        names(&registry)["gemini"],
        "Gemini (found)",
        "and the name of one found where nothing installed names it"
    );
}

#[test]
fn a_rename_keeps_the_runtime_and_publishes_the_new_name() {
    let (registry, launches, _) = registry(&[]);
    registry.adopt_settings(&settings(&["my-agent"], &[]), None);
    let before = registry.runtime(&id("my-agent")).unwrap();
    let mut changes = registry.subscribe();
    changes.borrow_and_update();

    registry.adopt_settings(&settings(&["my-agent"], &[("my-agent", "Renamed")]), None);

    assert!(changes.has_changed().unwrap(), "the new name is published");
    assert!(same_runtime(
        &registry.runtime(&id("my-agent")).unwrap(),
        &before
    ));
    assert!(registry.hosted().runs_on(&before), "nothing was retired");
    assert_eq!(names(&registry)["my-agent"], "Renamed");
    assert_eq!(launches.lock().unwrap().len(), 1, "nothing was relaunched");
}

#[test]
fn a_definition_by_hand_launches_as_it_says_with_its_command_beneath_home() {
    let (registry, launches, _) = registry(&[]);
    let home = if cfg!(windows) {
        PathBuf::from(r"C:\Users\someone")
    } else {
        PathBuf::from("/home/someone")
    };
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
    registry.adopt_settings(&defined, Some(&home));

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
    assert!(
        launched.launches_as(&expected),
        "launched as defined: {launched:?}"
    );
    assert_eq!(launched.display_name(), "my-agent");
}

#[test]
fn two_spellings_of_one_command_launch_as_one() {
    let spelled = |command: &str| {
        AcpProvider::new(id("my-agent"), ProviderSource::Manual, "my-agent", command)
    };
    let joined = Path::new("bin").join("my-agent");
    let native = spelled(joined.to_str().unwrap());
    // `bin/my-agent` is `bin\my-agent` on Windows; `bin//my-agent` is it everywhere.
    assert!(spelled("bin/my-agent").launches_as(&native));
    assert!(spelled("bin//my-agent").launches_as(&native));
    assert!(!spelled("bin/other-agent").launches_as(&native));
    // A bare name is looked for on `PATH`; `my-agent/` is a path.
    assert!(!spelled("my-agent/").launches_as(&spelled("my-agent")));
    assert!(spelled("my-agent").launches_as(&spelled("my-agent")));
}

#[test]
fn what_may_not_start_a_provider_and_what_only_the_settings_offer_are_passed_over() {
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
    registry.adopt_settings(&defined, None);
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

    // Nor is a definition by hand withdrawn but by the Settings.
    registry.adopt_settings(&settings(&["my-agent"], &[]), None);
    registry.withdraw(ProviderSource::Manual, &id("my-agent"));
    assert_eq!(listed(&registry), ["claude", "my-agent"]);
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
    let pinned = settings(&["my-agent"], &[("my-agent", "Mine")]);
    registry.adopt_settings(&pinned, None);
    let first = registry.runtime(&id("my-agent")).unwrap();
    let mut changes = registry.subscribe();
    changes.borrow_and_update();

    registry.adopt_settings(&pinned, None);
    // Shadowed, and named by the pin over its own name.
    registry.offer(from(ProviderSource::AutoDetected, "my-agent", "Shadowed"));

    assert!(same_runtime(
        &registry.runtime(&id("my-agent")).unwrap(),
        &first
    ));
    assert!(!changes.has_changed().unwrap());
    assert_eq!(launches.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_edit_retires_the_runtime_which_is_stopped_as_its_last_lease_goes() {
    let (registry, _, shutdowns) = registry(&[]);
    registry.adopt_settings(&settings(&["my-agent"], &[]), None);
    let before = registry.runtime(&id("my-agent")).unwrap();
    let (held, lease) = registry.lease(&before);
    assert!(same_runtime(&held, &before));
    let (_, second_lease) = registry.lease(&before);
    let mut let_go = registry.subscribe_let_go();

    registry.offer(from(ProviderSource::Registry, "other", "Other"));
    let mut edited = settings(&["my-agent"], &[]);
    edited
        .provider
        .acp
        .get_mut(&id("my-agent"))
        .unwrap()
        .launch
        .as_mut()
        .unwrap()
        .args = vec!["--acp".to_owned(), "--edited".to_owned()];
    registry.adopt_settings(&edited, None);

    assert!(
        !registry.hosted().runs_on(&before),
        "the old runtime is retired"
    );
    // Something still runs on it, so a stopping Server stops it too.
    assert_eq!(registry.every_runtime().len(), 3);
    assert_eq!(registry.launches_in_use().len(), 3);
    assert_eq!(shutdowns.load(Ordering::SeqCst), 0);

    // A lease taken of it now is of what replaced it.
    let (replacement, replacement_lease) = registry.lease(&before);
    assert!(same_runtime(
        &replacement,
        &registry.runtime(&id("my-agent")).unwrap()
    ));
    drop(replacement_lease);

    drop(lease);
    assert_eq!(
        shutdowns.load(Ordering::SeqCst),
        0,
        "one lease still holds it"
    );
    drop(second_lease);
    timeout(PATIENCE, let_go.changed())
        .await
        .expect("the last lease lets it go")
        .expect("the registry stands");
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(registry.every_runtime().len(), 2);
    assert_eq!(registry.launches_in_use().len(), 2);
}

#[tokio::test]
async fn a_runtime_nothing_runs_on_is_stopped_as_it_is_retired() {
    let (registry, _, shutdowns) = registry(&[]);
    registry.offer(from(ProviderSource::Registry, "gemini", "Gemini CLI"));
    let mut let_go = registry.subscribe_let_go();

    registry.withdraw(ProviderSource::Registry, &id("gemini"));

    timeout(PATIENCE, let_go.changed())
        .await
        .expect("it is let go at once")
        .expect("the registry stands");
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1);
    assert!(registry.every_runtime().is_empty());
}

#[test]
fn a_removed_provider_is_hosted_no_longer() {
    let (registry, _, _) = registry(&["claude"]);
    registry.adopt_settings(&settings(&["my-agent"], &[]), None);
    let held = registry.runtime(&id("my-agent")).unwrap();
    let (_, _lease) = registry.lease(&held);

    registry.adopt_settings(&EffectiveSettings::default(), None);

    assert_eq!(listed(&registry), ["claude"]);
    assert!(!registry.hosted().runs_on(&held));
    assert!(
        registry
            .every_runtime()
            .iter()
            .any(|runtime| same_runtime(runtime, &held))
    );
}

#[test]
fn only_withdrawing_the_offer_a_provider_runs_from_retires_it() {
    let (registry, _, _) = registry(&[]);
    registry.offer(from(
        ProviderSource::AutoDetected,
        "gemini",
        "Gemini (found)",
    ));
    registry.offer(from(ProviderSource::Registry, "gemini", "Gemini CLI"));

    assert!(registry.withdrawal_retires(ProviderSource::Registry, &id("gemini")));
    assert!(!registry.withdrawal_retires(ProviderSource::AutoDetected, &id("gemini")));
    assert!(!registry.withdrawal_retires(ProviderSource::Registry, &id("absent")));

    assert!(!registry.withdraw_retiring_nothing(ProviderSource::Registry, &id("gemini")));
    assert_eq!(
        registry.runtime(&id("gemini")).unwrap().source(),
        ProviderSource::Registry
    );
    assert!(registry.withdraw_retiring_nothing(ProviderSource::AutoDetected, &id("gemini")));
    registry.withdraw(ProviderSource::Registry, &id("gemini"));
    assert!(
        registry.runtime(&id("gemini")).is_none(),
        "nothing found is left"
    );
}
