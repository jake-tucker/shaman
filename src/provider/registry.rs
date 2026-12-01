//! The Providers a Server hosts, as one set every service reads, which changes while the Server
//! runs (ADR-0091).
//!
//! The Native Providers, and whatever runtimes a Server is built over, are hosted for as long
//! as the Server runs. Every other Provider is an ACP Provider, offered from one or more
//! sources: defined by hand as `provider.<id>.acp` in a Config Document, installed from the ACP
//! Registry, or found on this machine. Where several sources offer one ID the first of
//! **Manual > Registry > Auto-detected** wins and shadows the rest, and the name a reader knows
//! it by is its `provider.<id>.displayName` pin, else the name its source gives it, else its
//! raw ID. The hosted set lists the fixed runtimes first, in the order they were given (the
//! Native ones as `codex`, `copilot`, `claude`), then every ACP Provider by ID.
//!
//! Each change publishes a fresh [`HostedProviders`]. An ACP Provider whose launch is unchanged
//! keeps the very runtime it had, so what a service holds of it stays; one that changed gets a
//! new runtime, and the old one is retired: no new Session starts on it, a Session at work on it
//! drains its Turn there, and every Session idle on it lets its process go. A Provider no
//! source offers any more is retired the same way and hosted no longer.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use tokio::sync::watch;

use crate::protocol::{AcpLaunch, EffectiveSettings, ProviderId, ProviderSource};

use super::{AcpProvider, AcpRuntime, ProviderRuntime};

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
    offers: Mutex<Offers>,
    launch: AcpRuntimeFactory,
}

/// The Providers hosted at one moment, in listing order. Cheap to clone, and never changed in
/// place: a change of the hosted set is a new one.
#[derive(Clone)]
pub struct HostedProviders {
    runtimes: Arc<[Arc<dyn ProviderRuntime>]>,
}

impl HostedProviders {
    /// Every hosted Provider's runtime, the fixed ones first and then every ACP Provider by ID.
    pub fn iter(&self) -> std::slice::Iter<'_, Arc<dyn ProviderRuntime>> {
        self.runtimes.iter()
    }

    /// The runtime `provider` runs on, where it is hosted.
    pub fn get(&self, provider: &ProviderId) -> Option<&Arc<dyn ProviderRuntime>> {
        self.runtimes
            .iter()
            .find(|runtime| runtime.provider_id() == *provider)
    }

    /// Whether `runtime` is still the one its Provider runs on: false once it has been retired,
    /// for an edit or a removal.
    pub fn runs_on(&self, runtime: &Arc<dyn ProviderRuntime>) -> bool {
        self.runtimes
            .iter()
            .any(|hosted| same_runtime(hosted, runtime))
    }

    /// Whether this is the very set `other` is, published by the same change.
    pub fn is(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.runtimes, &other.runtimes)
    }

    pub fn is_empty(&self) -> bool {
        self.runtimes.is_empty()
    }

    pub fn len(&self) -> usize {
        self.runtimes.len()
    }
}

/// Whether `a` and `b` are one runtime. Compared by address alone, since one runtime's vtable
/// may differ between codegen units.
pub(crate) fn same_runtime(a: &Arc<dyn ProviderRuntime>, b: &Arc<dyn ProviderRuntime>) -> bool {
    std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b))
}

/// Where an ACP Provider is offered from, in the order one wins over another.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Precedence {
    Manual,
    Registry,
    AutoDetected,
}

impl Precedence {
    fn of(source: ProviderSource) -> Option<Self> {
        match source {
            ProviderSource::Manual => Some(Self::Manual),
            ProviderSource::Registry => Some(Self::Registry),
            ProviderSource::AutoDetected => Some(Self::AutoDetected),
            ProviderSource::Native => None,
        }
    }
}

/// What each source offers, what the user pins over it, and what runs as a result.
struct Offers {
    /// Hosted for as long as the Server runs, in the order given.
    fixed: Vec<Arc<dyn ProviderRuntime>>,
    /// What each source offers of each ACP Provider.
    offered: BTreeMap<ProviderId, BTreeMap<Precedence, AcpProvider>>,
    /// The `provider.<id>.displayName` pins in force.
    display_names: BTreeMap<ProviderId, String>,
    /// Each ACP Provider hosted, as it was launched, beside the runtime it runs on.
    running: BTreeMap<ProviderId, (AcpProvider, Arc<dyn ProviderRuntime>)>,
    /// Runtimes retired that something may still run a Session on, kept so a Server stopping
    /// stops them too.
    retired: Vec<Arc<dyn ProviderRuntime>>,
    /// Where a definition's command beginning with `~` is read beneath.
    home: Option<PathBuf>,
    /// The Settings last put in force, handed to each runtime as it is
    /// launched, as every hosted runtime is handed them as they change.
    settings: Option<EffectiveSettings>,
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

    /// A registry hosting `fixed`, in that order, which builds each ACP Provider's runtime with
    /// `launch`.
    pub fn launching_acp_with(
        fixed: Vec<Arc<dyn ProviderRuntime>>,
        launch: AcpRuntimeFactory,
    ) -> Self {
        let hosted = HostedProviders {
            runtimes: fixed.clone().into(),
        };
        Self {
            inner: Arc::new(RegistryInner {
                hosted: watch::channel(hosted).0,
                offers: Mutex::new(Offers {
                    fixed,
                    offered: BTreeMap::new(),
                    display_names: BTreeMap::new(),
                    running: BTreeMap::new(),
                    retired: Vec::new(),
                    home: None,
                    settings: None,
                }),
                launch,
            }),
        }
    }

    /// Reads a definition's command beginning with `~` beneath `home`.
    pub(crate) fn set_home(&self, home: Option<PathBuf>) {
        self.lock().home = home;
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

    /// Every runtime a Session may still run on: those hosted, and those retired that something
    /// still holds. A Server stopping stops them all.
    pub(crate) fn every_runtime(&self) -> Vec<Arc<dyn ProviderRuntime>> {
        let offers = self.lock();
        let mut runtimes = self.hosted().iter().cloned().collect::<Vec<_>>();
        runtimes.extend(offers.retired.iter().cloned());
        runtimes
    }

    /// Offers `provider` from its own source, the ACP Registry or this machine, in place of
    /// whatever that source offered under its ID before. A Provider defined by hand is offered
    /// by the Settings alone ([`Self::adopt_settings`]), and one under an ID no ACP Provider may
    /// take is passed over, as is one under the ID of a fixed runtime, which keeps it.
    pub fn offer(&self, provider: AcpProvider) {
        let precedence = match Precedence::of(provider.source()) {
            Some(Precedence::Manual) | None => {
                tracing::warn!(
                    provider = %provider.id(),
                    "only the Settings offer a provider defined by hand, and none offers a Native one"
                );
                return;
            }
            Some(precedence) => precedence,
        };
        if !provider.id().may_name_an_acp_provider() {
            tracing::warn!(provider = %provider.id(), "no ACP Provider may take this ID");
            return;
        }
        let mut offers = self.lock();
        offers
            .offered
            .entry(provider.id().clone())
            .or_default()
            .insert(precedence, provider);
        self.republish(&mut offers);
    }

    /// Withdraws what `source` offered of `provider`, leaving whatever another source offers of
    /// it to run.
    pub fn withdraw(&self, source: ProviderSource, provider: &ProviderId) {
        let Some(precedence) = Precedence::of(source) else {
            return;
        };
        let mut offers = self.lock();
        let Some(by_source) = offers.offered.get_mut(provider) else {
            return;
        };
        by_source.remove(&precedence);
        if by_source.is_empty() {
            offers.offered.remove(provider);
        }
        self.republish(&mut offers);
    }

    /// Takes what `settings` define by hand and pin as names: every `provider.<id>.acp` is the
    /// Manual offer of its ID, and no other Manual offer stands.
    pub(crate) fn adopt_settings(&self, settings: &EffectiveSettings) {
        let mut offers = self.lock();
        let home = offers.home.clone();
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
                && let Some(provider) = defined_by_hand(id, launch, home.as_deref())
            {
                manual.insert(id.clone(), provider);
            }
        }
        offers.display_names = display_names;
        offers.settings = Some(settings.clone());
        for by_source in offers.offered.values_mut() {
            by_source.remove(&Precedence::Manual);
        }
        offers.offered.retain(|_, by_source| !by_source.is_empty());
        for (id, provider) in manual {
            offers
                .offered
                .entry(id)
                .or_default()
                .insert(Precedence::Manual, provider);
        }
        self.republish(&mut offers);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Offers> {
        self.inner
            .offers
            .lock()
            .expect("Provider registry lock is not poisoned")
    }

    /// Settles what runs on what is offered and pinned now, publishing the hosted set where it
    /// changed.
    fn republish(&self, offers: &mut Offers) {
        let mut wanted = BTreeMap::new();
        for (id, by_source) in &offers.offered {
            if offers.fixed.iter().any(|fixed| fixed.provider_id() == *id) {
                continue;
            }
            let Some(winner) = by_source.values().next() else {
                continue;
            };
            let named = match offers.display_names.get(id) {
                Some(name) => winner.clone().with_display_name(name.clone()),
                None => winner.clone(),
            };
            wanted.insert(id.clone(), named);
        }
        let mut changed = false;
        let mut running = BTreeMap::new();
        let mut previous = std::mem::take(&mut offers.running);
        for (id, provider) in wanted {
            match previous.remove(&id) {
                Some((launched, runtime)) if launched == provider => {
                    running.insert(id, (launched, runtime));
                }
                stale => {
                    if let Some((_, runtime)) = stale {
                        offers.retired.push(runtime);
                    }
                    let runtime = (self.inner.launch)(provider.clone());
                    if let Some(settings) = &offers.settings {
                        runtime.apply_settings(settings);
                    }
                    running.insert(id, (provider, runtime));
                    changed = true;
                }
            }
        }
        for (_, (_, runtime)) in previous {
            offers.retired.push(runtime);
            changed = true;
        }
        offers.running = running;
        if changed {
            let runtimes = offers
                .fixed
                .iter()
                .cloned()
                .chain(offers.running.values().map(|(_, runtime)| runtime.clone()))
                .collect::<Vec<_>>();
            self.inner.hosted.send_replace(HostedProviders {
                runtimes: runtimes.into(),
            });
        }
        offers.let_go_of_retired();
    }
}

impl Offers {
    /// Lets go of each retired runtime nothing else holds, stopping whatever it still runs.
    fn let_go_of_retired(&mut self) {
        let (held, unheld): (Vec<_>, Vec<_>) = std::mem::take(&mut self.retired)
            .into_iter()
            .partition(|runtime| Arc::strong_count(runtime) > 1);
        self.retired = held;
        if unheld.is_empty() {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                for runtime in unheld {
                    if let Err(error) = runtime.shutdown().await {
                        tracing::debug!(
                            provider = %runtime.provider_id(),
                            "a retired Provider runtime stopped uncleanly: {error}"
                        );
                    }
                }
            });
        }
    }
}

/// The Manual offer `launch` makes of `id`, or nothing where it may not start a Provider.
fn defined_by_hand(
    id: &ProviderId,
    launch: &AcpLaunch,
    home: Option<&std::path::Path>,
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
    Some(
        AcpProvider::new(id.clone(), ProviderSource::Manual, id.as_str(), command)
            .with_args(launch.args.iter().cloned())
            .with_env(
                launch
                    .env
                    .variables()
                    .map(|(name, value)| (name.to_owned(), value.to_owned())),
            )
            .with_install_fix(format!(
                "install it, or correct the command provider.{id}.acp names in Shaman's settings"
            )),
    )
}

#[cfg(test)]
mod tests;
