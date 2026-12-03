//! The Providers a Server hosts, as one set every service reads, which changes while the Server
//! runs (ADR-0091).
//!
//! The Native Providers, and whatever runtimes a Server is built over, are hosted for as long
//! as the Server runs. Every other Provider is an ACP Provider, offered from one or more
//! sources: defined by hand as `provider.<id>.acp` in a Config Document, installed from the ACP
//! Registry, or found on this machine. Where several sources offer one ID the first of
//! **Manual > Registry > Auto-detected** wins and shadows the rest. The name a reader knows it
//! by is its `provider.<id>.displayName` pin, else the name the Registry or this machine gives
//! it, whichever offers it first, else its raw ID: a definition by hand names nothing, so one
//! shadowing an install keeps the install's name. The hosted set lists the fixed runtimes
//! first, in the order they were given (the Native ones as `codex`, `copilot`, `claude`), then
//! every ACP Provider by ID.
//!
//! Each change publishes a fresh [`HostedProviders`]. An ACP Provider whose launch is unchanged
//! keeps the very runtime it had, renamed or not, so what a service holds of it stays; one that
//! changed gets a new runtime, and the old one is retired: no new Session starts on it, a
//! Session at work on it drains its Turn there, and every Session idle on it lets its process
//! go. A Provider no source offers any more is retired the same way and hosted no longer.
//!
//! What runs on a runtime holds a [`RuntimeLease`] on it while it does. A retired runtime is
//! stopped the moment its last lease goes, and [`ProviderRegistry::subscribe_let_go`] hears it,
//! for whatever cleans up after a launch nothing runs on any longer.

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, Mutex},
};

use tokio::sync::watch;

use crate::{
    pricing::PricingSource,
    protocol::{AcpLaunch, EffectiveSettings, ProviderId, ProviderSource},
};

use super::{AcpProvider, AcpRuntime, ProviderRuntime};

/// The directory under a Server's data directory where an ACP Provider is asked about itself.
pub const ACP_PROBE_DIRECTORY: &str = "acp-probe";

/// Builds the runtime an ACP Provider runs on. Production builds an [`AcpRuntime`]; a test
/// injects its own, to run at millisecond scale or to stand a double in for the Provider.
pub type AcpRuntimeFactory = Arc<dyn Fn(AcpProvider) -> Arc<dyn ProviderRuntime> + Send + Sync>;

/// The Providers a Server hosts, shared by every service that asks one of them for anything.
#[derive(Clone)]
pub struct ProviderRegistry {
    inner: Arc<RegistryInner>,
}

struct RegistryInner {
    hosted: watch::Sender<HostedProviders>,
    state: Mutex<State>,
    launch: AcpRuntimeFactory,
    /// Counts each retired runtime let go of, once it has stopped.
    let_go: watch::Sender<u64>,
}

/// One hosted Provider: the runtime it runs on and the name a reader knows it by.
#[derive(Clone)]
struct Hosted {
    runtime: Arc<dyn ProviderRuntime>,
    display_name: Arc<str>,
}

/// The Providers hosted at one moment, in listing order. Cheap to clone, and never changed in
/// place: a change of the hosted set, a rename included, is a new one.
#[derive(Clone)]
pub struct HostedProviders {
    entries: Arc<[Hosted]>,
}

impl HostedProviders {
    /// Every hosted Provider's runtime, the fixed ones first and then every ACP Provider by ID.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<dyn ProviderRuntime>> {
        self.entries.iter().map(|hosted| &hosted.runtime)
    }

    /// Every hosted Provider's runtime beside the name a reader knows it by, which for an ACP
    /// Provider is the registry's to say rather than its runtime's.
    pub fn iter_named(&self) -> impl Iterator<Item = (&Arc<dyn ProviderRuntime>, &str)> {
        self.entries
            .iter()
            .map(|hosted| (&hosted.runtime, &*hosted.display_name))
    }

    /// The runtime `provider` runs on, where it is hosted.
    pub fn get(&self, provider: &ProviderId) -> Option<&Arc<dyn ProviderRuntime>> {
        self.iter()
            .find(|runtime| runtime.provider_id() == *provider)
    }

    /// The first hosted Provider the user has left on under `settings`: where a Session no
    /// Agent Selection names begins.
    pub fn first_enabled(&self, settings: &EffectiveSettings) -> Option<&Arc<dyn ProviderRuntime>> {
        self.iter().find(|runtime| runtime.is_enabled(settings))
    }

    /// Whether `runtime` is still the one its Provider runs on: false once it has been retired,
    /// for an edit or a removal.
    pub fn runs_on(&self, runtime: &Arc<dyn ProviderRuntime>) -> bool {
        self.iter().any(|hosted| same_runtime(hosted, runtime))
    }

    /// Whether this is the very set `other` is, published by the same change.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &other.entries)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Whether `a` and `b` are one runtime. Compared by address alone, since one runtime's vtable
/// may differ between codegen units.
pub(crate) fn same_runtime(a: &Arc<dyn ProviderRuntime>, b: &Arc<dyn ProviderRuntime>) -> bool {
    address(a) == address(b)
}

fn address(runtime: &Arc<dyn ProviderRuntime>) -> usize {
    Arc::as_ptr(runtime).cast::<()>() as usize
}

/// Something running on a runtime: a Session's actor, or an Errand. While one is held its
/// runtime is not stopped, retired or not; a retired runtime is stopped as its last one goes.
pub struct RuntimeLease {
    registry: ProviderRegistry,
    runtime: usize,
}

impl Drop for RuntimeLease {
    fn drop(&mut self) {
        self.registry.release(self.runtime);
    }
}

/// One hosted Provider as [`ProviderRegistry::listing`] tells it.
pub(crate) struct Listed {
    pub(crate) runtime: Arc<dyn ProviderRuntime>,
    pub(crate) display_name: String,
    /// The source it runs from: Native for a runtime hosted for as long as the Server runs.
    pub(crate) source: ProviderSource,
    /// Every other source offering it, in the order one would take its place.
    pub(crate) shadowed: Vec<ProviderSource>,
    /// What it was launched as, for an ACP Provider.
    pub(crate) launch: Option<AcpProvider>,
}

/// An ACP Provider as it was launched, beside the runtime it runs on.
struct Launched {
    provider: AcpProvider,
    runtime: Arc<dyn ProviderRuntime>,
}

/// What each source offers, what the user pins over it, and what runs as a result.
struct State {
    /// Hosted for as long as the Server runs, in the order given.
    fixed: Vec<Arc<dyn ProviderRuntime>>,
    /// What each source offers of each ACP Provider, the winning source first.
    offered: BTreeMap<ProviderId, BTreeMap<ProviderSource, AcpProvider>>,
    /// The `provider.<id>.displayName` pins in force.
    display_names: BTreeMap<ProviderId, String>,
    /// Each ACP Provider hosted.
    running: BTreeMap<ProviderId, Launched>,
    /// Runtimes retired that something still runs on, kept so a Server stopping stops them too.
    retired: Vec<Launched>,
    /// How many leases each runtime has, by its address.
    leases: HashMap<usize, usize>,
    /// The Settings last put in force, handed to each runtime as it is launched.
    settings: Option<EffectiveSettings>,
}

/// A Session's posture reads its Provider as the kind the registry hosts it as
/// now, so a Provider attached or edited while the Server runs takes the
/// posture of the kind it has become.
impl crate::sessions::ProviderKinds for ProviderRegistry {
    fn kind(&self, provider: &ProviderId) -> Option<crate::protocol::ProviderKind> {
        self.inner
            .hosted
            .borrow()
            .get(provider)
            .map(|runtime| runtime.kind())
    }
}

impl ProviderRegistry {
    /// A registry hosting `fixed`, in that order, and offered no ACP Provider yet, which runs
    /// each it comes to host on an [`AcpRuntime`].
    pub fn new(fixed: Vec<Arc<dyn ProviderRuntime>>) -> Self {
        Self::launching_acp_with(
            fixed,
            Arc::new(|provider| Arc::new(AcpRuntime::new(provider))),
        )
    }

    /// A registry hosting `fixed`, in that order, which runs each ACP Provider it comes to host
    /// on an [`AcpRuntime`] asking its Provider about itself in `acp-probe` under `data_dir`, a
    /// directory that is Shaman's own and holds nothing, and estimating each Cost its Provider
    /// does not report from `pricing`, where it is given one.
    pub fn probing_under(
        fixed: Vec<Arc<dyn ProviderRuntime>>,
        data_dir: &Path,
        pricing: Option<Arc<PricingSource>>,
    ) -> Self {
        let directory = data_dir.join(ACP_PROBE_DIRECTORY);
        Self::launching_acp_with(
            fixed,
            Arc::new(move |provider| {
                let runtime = AcpRuntime::new(provider).with_probe_directory(directory.clone());
                Arc::new(match &pricing {
                    Some(pricing) => runtime.with_pricing_source(pricing.clone()),
                    None => runtime,
                })
            }),
        )
    }

    /// A registry hosting `fixed`, in that order, which builds each ACP Provider's runtime with
    /// `launch`.
    pub fn launching_acp_with(
        fixed: Vec<Arc<dyn ProviderRuntime>>,
        launch: AcpRuntimeFactory,
    ) -> Self {
        let hosted = HostedProviders {
            entries: fixed
                .iter()
                .map(|runtime| Hosted {
                    runtime: runtime.clone(),
                    display_name: runtime.display_name().into(),
                })
                .collect(),
        };
        Self {
            inner: Arc::new(RegistryInner {
                hosted: watch::channel(hosted).0,
                state: Mutex::new(State {
                    fixed,
                    offered: BTreeMap::new(),
                    display_names: BTreeMap::new(),
                    running: BTreeMap::new(),
                    retired: Vec::new(),
                    leases: HashMap::new(),
                    settings: None,
                }),
                launch,
                let_go: watch::channel(0).0,
            }),
        }
    }

    /// The Providers hosted now.
    pub fn hosted(&self) -> HostedProviders {
        self.inner.hosted.borrow().clone()
    }

    /// The runtime `provider` runs on now, where it is hosted.
    pub fn runtime(&self, provider: &ProviderId) -> Option<Arc<dyn ProviderRuntime>> {
        self.inner.hosted.borrow().get(provider).cloned()
    }

    /// Hears each change of the hosted set.
    pub fn subscribe(&self) -> watch::Receiver<HostedProviders> {
        self.inner.hosted.subscribe()
    }

    /// Hears each retired runtime let go of: nothing runs on it any longer, and it has stopped.
    /// What it was launched from may then be cleaned up, where no launch still in use
    /// ([`Self::launches_in_use`]) names it.
    pub fn subscribe_let_go(&self) -> watch::Receiver<u64> {
        self.inner.let_go.subscribe()
    }

    /// Every ACP launch something may still run on: each hosted, and each retired that still
    /// has a lease.
    pub fn launches_in_use(&self) -> Vec<AcpProvider> {
        let state = self.lock();
        state
            .running
            .values()
            .chain(&state.retired)
            .map(|launched| launched.provider.clone())
            .collect()
    }

    /// Holds the runtime to run on for as long as the lease lives, so it is not stopped under
    /// what runs on it, retired or not. That is `runtime`, unless it was retired since it was
    /// read and its Provider runs on another now, which is held and answered instead: what is
    /// about to begin never begins on a runtime already let go.
    pub fn lease(
        &self,
        runtime: &Arc<dyn ProviderRuntime>,
    ) -> (Arc<dyn ProviderRuntime>, RuntimeLease) {
        let mut state = self.lock();
        let hosted = self.hosted();
        let runtime = if hosted.runs_on(runtime) {
            runtime.clone()
        } else {
            hosted
                .get(&runtime.provider_id())
                .cloned()
                .unwrap_or_else(|| runtime.clone())
        };
        let held = address(&runtime);
        *state.leases.entry(held).or_default() += 1;
        (
            runtime,
            RuntimeLease {
                registry: self.clone(),
                runtime: held,
            },
        )
    }

    /// Every hosted Provider as one moment has it, in listing order: beside the name a reader
    /// knows it by, every source offering it and what it was launched as.
    pub(crate) fn listing(&self) -> Vec<Listed> {
        let state = self.lock();
        // Published under the lock, so it is the very set `state` settled on.
        let hosted = self.hosted();
        hosted
            .entries
            .iter()
            .map(|hosted| {
                let id = hosted.runtime.provider_id();
                let launch = state
                    .running
                    .get(&id)
                    .filter(|launched| same_runtime(&launched.runtime, &hosted.runtime))
                    .map(|launched| launched.provider.clone());
                let (source, shadowed) = match (&launch, state.offered.get(&id)) {
                    (Some(launched), Some(by_source)) => (
                        launched.source(),
                        by_source
                            .keys()
                            .copied()
                            .filter(|source| *source != launched.source())
                            .collect(),
                    ),
                    _ => (hosted.runtime.source(), Vec::new()),
                };
                Listed {
                    runtime: hosted.runtime.clone(),
                    display_name: hosted.display_name.to_string(),
                    source,
                    shadowed,
                    launch,
                }
            })
            .collect()
    }

    /// Every source offering the ACP Provider `provider` now, the one it runs from first.
    pub(crate) fn offered_by(&self, provider: &ProviderId) -> Vec<ProviderSource> {
        self.lock()
            .offered
            .get(provider)
            .map(|by_source| by_source.keys().copied().collect())
            .unwrap_or_default()
    }

    /// Every runtime a Session may still run on: those hosted, and those retired that something
    /// still holds. A Server stopping stops them all.
    pub(crate) fn every_runtime(&self) -> Vec<Arc<dyn ProviderRuntime>> {
        let state = self.lock();
        let mut runtimes = self.hosted().iter().cloned().collect::<Vec<_>>();
        runtimes.extend(state.retired.iter().map(|retired| retired.runtime.clone()));
        runtimes
    }

    /// Offers `provider` from its own source, the ACP Registry or this machine, in place of
    /// whatever that source offered under its ID before. A Provider defined by hand is offered
    /// by the Settings alone ([`Self::adopt_settings`]), and one under an ID no ACP Provider may
    /// take is passed over, as is one under the ID of a fixed runtime, which keeps it.
    pub fn offer(&self, provider: AcpProvider) {
        if !offered_outside_the_settings(provider.source(), provider.id()) {
            return;
        }
        if !provider.id().may_name_an_acp_provider() {
            tracing::warn!(provider = %provider.id(), "no ACP Provider may take this ID");
            return;
        }
        let mut state = self.lock();
        state
            .offered
            .entry(provider.id().clone())
            .or_default()
            .insert(provider.source(), provider);
        self.republish(&mut state);
    }

    /// Withdraws what `source`, the ACP Registry or this machine, offered of `provider`, leaving
    /// whatever another source offers of it to run. A Provider defined by hand is withdrawn by
    /// the Settings alone, as it is offered. Where a Session on it may be Working, withdraw it
    /// through the Server's `ProviderRemovals`, which waits for that Session.
    pub fn withdraw(&self, source: ProviderSource, provider: &ProviderId) {
        if !offered_outside_the_settings(source, provider) {
            return;
        }
        let mut state = self.lock();
        self.withdraw_locked(&mut state, source, provider);
    }

    fn withdraw_locked(&self, state: &mut State, source: ProviderSource, provider: &ProviderId) {
        let Some(by_source) = state.offered.get_mut(provider) else {
            return;
        };
        by_source.remove(&source);
        if by_source.is_empty() {
            state.offered.remove(provider);
        }
        self.republish(state);
    }

    /// Whether taking away what `source` offers of `provider` would retire the runtime it runs
    /// on: whether that offer is the one it runs from.
    pub fn withdrawal_retires(&self, source: ProviderSource, provider: &ProviderId) -> bool {
        self.lock().runs_from(source, provider)
    }

    /// Withdraws what `source` offers of `provider` where that retires nothing, another
    /// source's offer shadowing it, answering whether it did.
    pub fn withdraw_retiring_nothing(&self, source: ProviderSource, provider: &ProviderId) -> bool {
        if !offered_outside_the_settings(source, provider) {
            return false;
        }
        let mut state = self.lock();
        if state.runs_from(source, provider) {
            return false;
        }
        self.withdraw_locked(&mut state, source, provider);
        true
    }

    /// Takes what `settings` define by hand and pin as names: every `provider.<id>.acp` is the
    /// Manual offer of its ID, a command beginning with `~` read beneath `home`, and no other
    /// Manual offer stands. Each runtime launched from here on is handed `settings`, as every
    /// one already hosted is by whatever puts them in force.
    pub(crate) fn adopt_settings(&self, settings: &EffectiveSettings, home: Option<&Path>) {
        let mut state = self.lock();
        let mut manual = BTreeMap::new();
        let mut display_names = BTreeMap::new();
        for (id, pinned) in &settings.provider.acp {
            if !id.may_name_an_acp_provider() {
                continue;
            }
            if let Some(name) = &pinned.display_name {
                display_names.insert(id.clone(), name.clone());
            }
            if let Some(launch) = &pinned.launch
                && let Some(provider) = defined_by_hand(id, launch, home)
            {
                manual.insert(id.clone(), provider);
            }
        }
        state.display_names = display_names;
        state.settings = Some(settings.clone());
        for by_source in state.offered.values_mut() {
            by_source.remove(&ProviderSource::Manual);
        }
        state.offered.retain(|_, by_source| !by_source.is_empty());
        for (id, provider) in manual {
            state
                .offered
                .entry(id)
                .or_default()
                .insert(ProviderSource::Manual, provider);
        }
        self.republish(&mut state);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .expect("Provider registry lock is not poisoned")
    }

    /// Settles what runs on what is offered and pinned now, publishing the hosted set where it,
    /// or a name in it, changed. A runtime is launched under the lock, which keeps one change
    /// whole against another; building one starts nothing.
    fn republish(&self, state: &mut State) {
        let mut previous = std::mem::take(&mut state.running);
        let mut retiring = Vec::new();
        for (id, by_source) in &state.offered {
            if state.fixed.iter().any(|fixed| fixed.provider_id() == *id) {
                continue;
            }
            let Some(winner) = by_source.values().next() else {
                continue;
            };
            match previous.remove(id) {
                Some(launched) if launched.provider.launches_as(winner) => {
                    state.running.insert(id.clone(), launched);
                }
                stale => {
                    retiring.extend(stale);
                    let runtime = (self.inner.launch)(winner.clone());
                    if let Some(settings) = &state.settings {
                        runtime.apply_settings(settings);
                    }
                    state.running.insert(
                        id.clone(),
                        Launched {
                            provider: winner.clone(),
                            runtime,
                        },
                    );
                }
            }
        }
        retiring.extend(previous.into_values());
        let hosted = HostedProviders {
            entries: state
                .fixed
                .iter()
                .map(|runtime| Hosted {
                    runtime: runtime.clone(),
                    display_name: runtime.display_name().into(),
                })
                .chain(state.running.iter().map(|(id, launched)| Hosted {
                    runtime: launched.runtime.clone(),
                    display_name: state.display_name(id).into(),
                }))
                .collect(),
        };
        self.inner.hosted.send_if_modified(|published| {
            let unchanged = published.len() == hosted.len()
                && published
                    .entries
                    .iter()
                    .zip(hosted.entries.iter())
                    .all(|(was, is)| {
                        same_runtime(&was.runtime, &is.runtime)
                            && was.display_name == is.display_name
                    });
            if !unchanged {
                *published = hosted;
            }
            !unchanged
        });
        for launched in retiring {
            self.retire(state, launched);
        }
    }

    /// Retires `launched`: let go of at once where nothing holds a lease on it, and kept until
    /// its last lease goes where something does.
    fn retire(&self, state: &mut State, launched: Launched) {
        if state.leases.contains_key(&address(&launched.runtime)) {
            state.retired.push(launched);
        } else {
            self.let_go(launched);
        }
    }

    /// Gives back one lease on the runtime at `runtime`, letting it go where it was retired
    /// and this was its last.
    fn release(&self, runtime: usize) {
        let mut state = self.lock();
        let Some(leases) = state.leases.get_mut(&runtime) else {
            return;
        };
        *leases -= 1;
        if *leases > 0 {
            return;
        }
        state.leases.remove(&runtime);
        if let Some(place) = state
            .retired
            .iter()
            .position(|retired| address(&retired.runtime) == runtime)
        {
            let launched = state.retired.swap_remove(place);
            self.let_go(launched);
        }
    }

    /// Stops a retired runtime nothing runs on, then tells whoever hears it.
    fn let_go(&self, launched: Launched) {
        let let_go = self.inner.let_go.clone();
        let told = move || let_go.send_modify(|count| *count = count.wrapping_add(1));
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            told();
            return;
        };
        handle.spawn(async move {
            if let Err(error) = launched.runtime.shutdown().await {
                tracing::debug!(
                    provider = %launched.provider.id(),
                    "a retired Provider runtime stopped uncleanly: {error}"
                );
            }
            drop(launched);
            told();
        });
    }
}

impl State {
    /// Whether `provider` runs from what `source` offers of it.
    fn runs_from(&self, source: ProviderSource, provider: &ProviderId) -> bool {
        self.running.contains_key(provider)
            && self
                .offered
                .get(provider)
                .and_then(|by_source| by_source.keys().next())
                == Some(&source)
    }

    /// The name a reader knows the ACP Provider `id` by: its pin, else the name the first
    /// source but a definition by hand gives it, else its ID.
    fn display_name(&self, id: &ProviderId) -> String {
        self.display_names
            .get(id)
            .cloned()
            .or_else(|| {
                self.offered.get(id).and_then(|by_source| {
                    by_source
                        .iter()
                        .find(|(source, _)| **source != ProviderSource::Manual)
                        .map(|(_, provider)| provider.display_name().to_owned())
                })
            })
            .unwrap_or_else(|| id.to_string())
    }
}

/// Whether `source` offers and withdraws `provider` through the registry itself: the ACP
/// Registry and this machine do, while the Settings offer a definition by hand and nothing
/// offers a Native Provider.
fn offered_outside_the_settings(source: ProviderSource, provider: &ProviderId) -> bool {
    match source {
        ProviderSource::Registry | ProviderSource::AutoDetected => true,
        ProviderSource::Manual | ProviderSource::Native => {
            tracing::warn!(
                %provider,
                "only the Settings offer or withdraw a provider defined by hand, and nothing a \
                 Native one"
            );
            false
        }
    }
}

/// The Manual offer `launch` makes of `id`, or nothing where it may not start a Provider. It
/// names nothing of its own, so it goes by its ID unless something else names it.
fn defined_by_hand(
    id: &ProviderId,
    launch: &AcpLaunch,
    home: Option<&Path>,
) -> Option<AcpProvider> {
    if let Some(refusal) = launch.refusal() {
        tracing::warn!(provider = %id, "a provider defined by hand cannot start: {refusal}");
        return None;
    }
    let Some(command) = crate::paths::expand_home(&launch.command, home) else {
        tracing::warn!(
            provider = %id,
            "a provider defined by hand names a command beneath a home this machine has none of"
        );
        return None;
    };
    let install_fix = super::acp::toolchain_install_fix(id.as_str(), command.as_os_str())
        .unwrap_or_else(|| {
            format!(
                "install it, or correct the command provider.{id}.acp names in Shaman's settings"
            )
        });
    Some(
        AcpProvider::new(id.clone(), ProviderSource::Manual, id.as_str(), command)
            .with_args(launch.args.iter().cloned())
            .with_env(
                launch
                    .env
                    .variables()
                    .map(|(name, value)| (name.to_owned(), value.to_owned())),
            )
            .with_install_fix(install_fix),
    )
}

#[cfg(test)]
mod tests;
