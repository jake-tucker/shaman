use std::sync::{Arc, Mutex};

use futures_util::future::join_all;
use tokio::sync::watch;

use crate::{
    protocol::{
        AgentSelection, AgentSelectionMaterializationError, ApprovalPosture, ModelAvailability,
        ModelCatalog, ModelDescriptor, ModelId, ModelOptionDescriptor, ModelOptionKind,
        ModelOptionRole, ModelOptionSelection, ProviderCatalogStatus, ProviderId, ProviderKind,
        ProviderModelCatalog, ProviderSource, ProviderUnavailability, SessionTimestamp,
        SettingsSnapshot,
    },
    provider::{
        HostedProviders, ProviderError, ProviderModelDiscovery, ProviderRegistry, ProviderRuntime,
        validate_models,
    },
};

/// The Model Catalog one Provider served the last time discovery succeeded,
/// as Shaman remembers it across restarts. Only a successful discovery is
/// remembered: a failure or an unavailability is a fact about the environment
/// Shaman re-reads rather than replays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RememberedProviderCatalog {
    pub(crate) provider: ProviderId,
    pub(crate) models: Vec<ModelDescriptor>,
    pub(crate) warning: Option<String>,
    pub(crate) discovered_at: SessionTimestamp,
}

/// Where a remembered catalog is kept: what was remembered before this
/// process started, and where each successful discovery is written so the
/// next process starts from it.
pub(crate) struct CatalogMemory {
    pub(crate) remembered: Vec<RememberedProviderCatalog>,
    pub(crate) remember: Option<RememberCatalog>,
}

pub(crate) type RememberCatalog = Arc<dyn Fn(RememberedProviderCatalog) + Send + Sync>;

impl CatalogMemory {
    /// A memory that remembers nothing and is written nowhere, for a service
    /// that lives only as long as its process.
    #[cfg(test)]
    pub(crate) fn none() -> Self {
        Self {
            remembered: Vec::new(),
            remember: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ModelCatalogService {
    /// One catalog for each Provider hosted, as the registry last said.
    providers: Arc<Mutex<Catalogs>>,
    /// Bumped whenever what [`Self::current`] would answer changes: a
    /// discovery settling, a Provider's Enablement turning, or a Provider
    /// coming to be hosted, replaced, or hosted no longer. A stream pushing
    /// the catalog to clients waits on it.
    changes: watch::Sender<u64>,
    registry: ProviderRegistry,
    settings: watch::Receiver<SettingsSnapshot>,
    remember: Option<RememberCatalog>,
}

/// The catalogs of the Providers hosted when the registry last changed, and
/// whatever an earlier process remembered of a Provider not hosted yet.
struct Catalogs {
    hosted: HostedProviders,
    catalogs: Arc<Vec<ProviderCatalog>>,
    remembered: Vec<RememberedProviderCatalog>,
}

#[derive(Clone)]
struct ProviderCatalog {
    runtime: Arc<dyn ProviderRuntime>,
    provider: ProviderId,
    display_name: String,
    state: Arc<Mutex<CatalogState>>,
    generation: watch::Sender<u64>,
    changes: watch::Sender<u64>,
    remember: Option<RememberCatalog>,
    /// The effective Settings in force, read whenever this catalog is about to
    /// consult its Provider. A Provider the user turned off is never asked for
    /// its Models, so no process starts on its behalf.
    settings: watch::Receiver<SettingsSnapshot>,
    /// What the Settings said of this Provider when last looked at, so a
    /// change of them is told from one leaving it as it was.
    followed: Arc<Mutex<FollowedSettings>>,
}

/// What the Settings said of one Provider when last looked at.
struct FollowedSettings {
    enabled: bool,
    catalog_settings: u64,
    approval_posture: Option<ApprovalPosture>,
}

#[derive(Default)]
struct CatalogState {
    models: Option<Vec<ModelDescriptor>>,
    /// Whether `models` stand in for none the Provider named
    /// ([`crate::provider::ProviderModelDiscovery::stand_in`]).
    stand_in: bool,
    warning: Option<String>,
    failure: Option<CatalogFailure>,
    refreshing: bool,
    /// Whether this process has heard the Provider's own answer yet, whatever
    /// it was: a failure is an answer too, and one to re-read when the user
    /// asks rather than on every connect. A remembered catalog serves Models
    /// without setting this, which is what lets a connecting client ask for
    /// the live answer exactly once.
    discovered_live: bool,
    /// Whether the discovery running answers for Settings no longer in force,
    /// and so is to be followed by another.
    rediscover: bool,
    /// Whether the catalog is of a runtime that
    /// [`ProviderRuntime::discovers_when_read`], as it is from the moment it is
    /// made, and still waits for a client to read the catalog before its
    /// Provider is asked what it offers. Any discovery beginning answers it.
    awaiting_reader: bool,
}

impl CatalogState {
    fn remembered(remembered: RememberedProviderCatalog) -> Self {
        Self {
            models: Some(remembered.models),
            warning: remembered.warning,
            ..Self::default()
        }
    }

    /// The Models held, where they are the Provider's own rather than
    /// stand-ins.
    fn real_models(&self) -> Option<Vec<ModelDescriptor>> {
        self.models.clone().filter(|_| !self.stand_in)
    }
}

/// What a catalog makes of a Provider's answer.
enum Admitted {
    /// The answer is served.
    Models(ProviderModelDiscovery),
    /// The answer only stands in for Models the catalog already serves, which
    /// it keeps.
    Kept,
}

/// How the last discovery failed: what it said, and — when it failed because
/// the Provider cannot be used at all rather than because the catalog call
/// itself went wrong — the typed condition the user fixes outside Shaman.
struct CatalogFailure {
    message: String,
    unavailable: Option<CatalogUnavailability>,
}

/// The condition that left a Provider unusable, with what its own check said
/// fixes it.
struct CatalogUnavailability {
    reason: ProviderUnavailability,
    fix: String,
}

impl ModelCatalogService {
    /// Builds the catalog over `runtimes` and arms the watch that re-discovers
    /// a Provider the moment the user turns it back on. Arming is part of
    /// construction rather than a step a caller takes afterwards, because a
    /// caller that forgot it would get a service that quietly never re-consults
    /// an enabled Provider; the cost is that this needs a reactor to spawn on.
    ///
    /// `memory` seeds each Provider with the catalog remembered from the last
    /// process, so Models are served by name before any Provider is asked. A
    /// remembered catalog that fails the same checks a live one must pass, or
    /// names a Provider this server does not host, is dropped rather than
    /// served.
    pub(crate) fn new(
        registry: ProviderRegistry,
        settings: watch::Receiver<SettingsSnapshot>,
        memory: CatalogMemory,
    ) -> Self {
        let CatalogMemory {
            remembered,
            remember,
        } = memory;
        let (changes, _) = watch::channel(0);
        let hosted = registry.hosted();
        let service = Self {
            providers: Arc::new(Mutex::new(Catalogs {
                hosted: hosted.clone(),
                catalogs: Arc::new(Vec::new()),
                remembered,
            })),
            changes,
            registry,
            settings: settings.clone(),
            remember,
        };
        {
            let mut catalogs = service.lock();
            let built = hosted
                .iter_named()
                .map(|(runtime, name)| service.catalog_for(runtime, name, &mut catalogs.remembered))
                .collect();
            catalogs.catalogs = Arc::new(built);
        }
        service.refresh_providers_as_they_are_enabled(settings);
        service.follow_hosted_providers();
        service
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Catalogs> {
        self.providers
            .lock()
            .expect("Model catalog lock is not poisoned")
    }

    /// The catalog of `runtime`'s Provider, which a reader knows as
    /// `display_name`, seeded with what an earlier process remembered of it
    /// where that passes the checks a live catalog must; a remembered catalog
    /// is taken by the first runtime of its Provider, and is not served by one
    /// replacing it.
    fn catalog_for(
        &self,
        runtime: &Arc<dyn ProviderRuntime>,
        display_name: &str,
        remembered: &mut Vec<RememberedProviderCatalog>,
    ) -> ProviderCatalog {
        let provider = runtime.provider_id();
        let state = remembered
            .iter()
            .position(|candidate| candidate.provider == provider)
            .map(|index| remembered.swap_remove(index))
            .filter(
                |candidate| match admissible_discovery(&provider, &candidate.models) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(
                            %provider,
                            "dropping the remembered Model Catalog: {error}"
                        );
                        false
                    }
                },
            )
            .map(|mut candidate| {
                candidate.models = runtime
                    .models_offered_under(candidate.models, &self.settings.borrow().settings);
                candidate
            })
            .map_or_else(CatalogState::default, CatalogState::remembered);
        // Made under the catalogs' lock, so no reader finds it before it waits for one.
        let state = CatalogState {
            awaiting_reader: runtime.discovers_when_read(),
            ..state
        };
        let in_force = self.settings.borrow();
        let followed = FollowedSettings {
            enabled: runtime.is_enabled(&in_force.settings),
            catalog_settings: runtime.catalog_settings_fingerprint(&in_force.settings),
            approval_posture: ApprovalPosture::for_provider(
                &provider,
                Some(runtime.kind()),
                &in_force.settings,
            ),
        };
        drop(in_force);
        let catalog = ProviderCatalog {
            provider,
            display_name: display_name.to_owned(),
            runtime: runtime.clone(),
            state: Arc::new(Mutex::new(state)),
            generation: watch::channel(0).0,
            changes: self.changes.clone(),
            remember: self.remember.clone(),
            settings: self.settings.clone(),
            followed: Arc::new(Mutex::new(followed)),
        };
        self.follow_learning(&catalog);
        catalog
    }

    /// Takes in whatever `catalog`'s runtime learns of its Models while its
    /// Sessions run, for as long as its Provider runs on it: a runtime retired
    /// teaches nothing of the catalog its successor holds.
    fn follow_learning(&self, catalog: &ProviderCatalog) {
        let Some(mut learned) = catalog.runtime.subscribe_learned_models() else {
            return;
        };
        let catalog = catalog.clone();
        let mut hosted = self.registry.subscribe();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    discovery = learned.recv() => match discovery {
                        Ok(discovery) => {
                            if !hosted.borrow().runs_on(&catalog.runtime) {
                                break;
                            }
                            catalog.learn(discovery);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                            tracing::debug!(
                                provider = %catalog.provider,
                                missed,
                                "passed over Models learned faster than they were taken in"
                            );
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    },
                    changed = hosted.changed() => {
                        if changed.is_err() || !hosted.borrow_and_update().runs_on(&catalog.runtime) {
                            break;
                        }
                    }
                }
            }
        });
    }

    /// One catalog for each Provider hosted now, reconciled with the registry
    /// where it has changed since they were last read, and discovery begun of
    /// what that leaves fresh: a Provider newly hosted is given a catalog, and
    /// one whose runtime was replaced a fresh one, each asked for its Models
    /// at once where it is on — but for one whose runtime
    /// [`ProviderRuntime::discovers_when_read`], which waits for a client to
    /// read the catalog ([`Self::read`]); one renamed keeps its catalog under
    /// its new name; and one hosted no longer is let go, its runtime with it.
    /// The hosted set is read under the catalogs' lock, so a reader that read
    /// an older one never puts it back over a newer.
    fn reconcile_and_begin_discovery(&self) -> Arc<Vec<ProviderCatalog>> {
        let mut catalogs = self.lock();
        let hosted = self.registry.hosted();
        if catalogs.hosted.is(&hosted) {
            return catalogs.catalogs.clone();
        }
        let mut fresh = Vec::new();
        let mut built = Vec::with_capacity(hosted.len());
        let Catalogs {
            catalogs: before,
            remembered,
            ..
        } = &mut *catalogs;
        for (runtime, name) in hosted.iter_named() {
            match before
                .iter()
                .find(|catalog| crate::provider::same_runtime(&catalog.runtime, runtime))
            {
                Some(same) => built.push(ProviderCatalog {
                    display_name: name.to_owned(),
                    ..same.clone()
                }),
                None => {
                    let catalog = self.catalog_for(runtime, name, remembered);
                    fresh.push(catalog.clone());
                    built.push(catalog);
                }
            }
        }
        catalogs.hosted = hosted;
        catalogs.catalogs = Arc::new(built);
        let current = catalogs.catalogs.clone();
        drop(catalogs);
        // A Provider newly hosted, or edited, is asked at once what it offers
        // now, where it is on — but one that would be launched for the asking
        // was made waiting for a client to read the catalog
        // ([`Self::catalog_for`]), so neither a Server starting nor what it
        // hosts changing launches it by itself.
        for catalog in fresh {
            if !catalog.runtime.discovers_when_read() && catalog.is_enabled() {
                catalog.begin_refresh();
            }
        }
        self.changes.send_modify(|changes| *changes += 1);
        current
    }

    /// Follows the registry, so a Provider coming to be hosted, replaced, or
    /// hosted no longer reaches every client as the change is made.
    fn follow_hosted_providers(&self) {
        let service = self.clone();
        let mut hosted = self.registry.subscribe();
        tokio::spawn(async move {
            while hosted.changed().await.is_ok() {
                hosted.borrow_and_update();
                service.reconcile_and_begin_discovery();
            }
        });
    }

    /// Every catalog, reconciled, as a client reads them: discovery is begun
    /// of every Provider on whose catalog waits for a reader to ask it.
    fn read(&self) -> Arc<Vec<ProviderCatalog>> {
        let catalogs = self.reconcile_and_begin_discovery();
        for catalog in catalogs.iter() {
            catalog.begin_refresh_if_awaiting_reader();
        }
        catalogs
    }

    /// The catalogs a client is told of: every Native Provider, on or off,
    /// and every ACP Provider the user turned on, installed, or defined by
    /// hand. One Shaman merely found on this machine is left out until the
    /// user turns it on, so nothing they never chose clutters a Remote's,
    /// a thin Client's, or a Sidekick's list (ADR-0091). Reading them is a
    /// client's read ([`Self::read`]).
    fn published(&self) -> Vec<ProviderCatalog> {
        self.read()
            .iter()
            .filter(|catalog| catalog.is_published())
            .cloned()
            .collect()
    }

    /// The catalog as it stands, without asking any Provider. What a
    /// connecting client is shown first, and what it is shown again each time
    /// [`Self::subscribe`] reports a change.
    pub(crate) fn current(&self) -> ModelCatalog {
        ModelCatalog {
            providers: self
                .published()
                .iter()
                .map(ProviderCatalog::current_or_disabled)
                .collect(),
        }
    }

    /// Announces every change to what [`Self::current`] answers.
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Asks each enabled Provider for its Models if this process has not yet
    /// heard its answer. A client connecting to a server that so far serves
    /// only what it remembered is what calls this; a Provider already
    /// discovered live is left alone, so reconnecting clients cost nothing.
    pub(crate) fn warm(&self) {
        Self::warm_among(&self.read(), |_| true);
    }

    /// Warms the catalog as [`Self::warm`] does, for the Server acting on its
    /// own with no client reading — about to wake for a scheduled Compaction,
    /// say — so a Provider that would be launched for the asking
    /// ([`ProviderRuntime::discovers_when_read`]) is left to wait for a client.
    pub(crate) fn warm_unread(&self) {
        Self::warm_among(&self.reconcile_and_begin_discovery(), |catalog| {
            !catalog.runtime.discovers_when_read()
        });
    }

    fn warm_among(catalogs: &[ProviderCatalog], asks: impl Fn(&ProviderCatalog) -> bool) {
        for catalog in catalogs {
            if !catalog.is_enabled() || !asks(catalog) {
                continue;
            }
            let mut state = catalog
                .state
                .lock()
                .expect("Model catalog lock is not poisoned");
            if !state.discovered_live {
                catalog.begin_refresh_locked(&mut state);
            }
        }
    }

    /// Discovers a Provider's Models the moment the user turns it back on, so
    /// enabling it and using it are one step. A Provider disabled at startup
    /// was never consulted and has no cache to fall back on, so without this it
    /// would come back as a Provider with no Models until something asked
    /// again. A change of a Setting a Provider's catalog depends on discovers it
    /// again too, taking away at once whatever the Setting no longer lets it
    /// offer. A change to a Provider's Approval Posture Setting republishes the
    /// catalog without re-discovering its Models.
    fn refresh_providers_as_they_are_enabled(
        &self,
        mut settings: watch::Receiver<SettingsSnapshot>,
    ) {
        let service = self.clone();
        tokio::spawn(async move {
            while settings.changed().await.is_ok() {
                let mut turned = false;
                for catalog in service.reconcile_and_begin_discovery().iter() {
                    turned |= catalog.follow_settings();
                }
                if turned {
                    service.changes.send_modify(|changes| *changes += 1);
                }
            }
        });
    }

    pub(crate) async fn list(&self) -> ModelCatalog {
        ModelCatalog {
            providers: join_all(self.published().iter().map(ProviderCatalog::list)).await,
        }
    }

    pub(crate) async fn refresh(&self) -> ModelCatalog {
        ModelCatalog {
            providers: join_all(self.published().iter().map(ProviderCatalog::refresh)).await,
        }
    }

    /// The catalog as this process has found it, for a reader that must never
    /// provoke a re-check: an Agent asking through the Broker. Availability is
    /// never remembered across restarts, so an enabled Provider this process
    /// has not yet asked is asked once — even one whose Models are remembered,
    /// which would otherwise be reported usable on the strength of a past run
    /// — and one whose first answer is still coming is waited for. A Provider
    /// that has answered this process — Models, failure, or unavailability —
    /// is not asked again.
    pub(crate) async fn known(&self) -> ModelCatalog {
        ModelCatalog {
            providers: join_all(self.published().iter().map(ProviderCatalog::known)).await,
        }
    }

    /// The Agent Selection a fresh Landing starts from: hosted Providers are
    /// consulted in their fixed built-in order, and the first selectable one
    /// whose cached catalog carries a default Model supplies it. A Provider the
    /// user cannot use yet — or has turned off — is passed over, so a first
    /// Prompt never lands on a Provider that will not work.
    pub(crate) fn default_selection(&self) -> Option<AgentSelection> {
        self.reconcile_and_begin_discovery()
            .iter()
            .find_map(ProviderCatalog::default_selection)
    }

    /// The Agent Selection an Errand at `provider` runs under: the Errand
    /// Selection that Provider declares, and its default Model when the
    /// declaration names something its catalog no longer carries. Nothing while
    /// it has neither, which is the point at which whoever asked for the Errand
    /// gives up on it rather than guessing at a Model.
    ///
    /// `pinned` is a Selection the caller insists on — a Setting pinning one
    /// for every Errand of its purpose — which stands in for the Provider's own
    /// declaration and is then resolved by exactly the same rules. A user who
    /// pins a Model has said which Model to prefer, not that the Errand should
    /// fail once that Model goes.
    ///
    /// This resolves afresh on every Errand rather than once at startup,
    /// because a Provider's catalog changes underneath a running server and a
    /// Model that has gone should cost one Errand its cheapness rather than
    /// cost every Errand its answer.
    pub(crate) async fn resolved_errand_selection(
        &self,
        provider: &ProviderId,
        pinned: Option<&AgentSelection>,
    ) -> Option<AgentSelection> {
        let catalog = self
            .reconcile_and_begin_discovery()
            .iter()
            .find(|catalog| &catalog.provider == provider)?
            .clone();
        catalog.resolved_errand_selection(pinned).await
    }

    /// The Agent Selection an Errand belonging to no Session runs under where
    /// the Landing has none to go by: that of the first Provider, in their
    /// fixed order, that is turned on and offers a Model, each asked for its
    /// Models where it has yet to be.
    pub(crate) async fn first_errand_selection(&self) -> Option<AgentSelection> {
        let catalogs = self.reconcile_and_begin_discovery();
        for catalog in catalogs.iter().filter(|catalog| catalog.is_enabled()) {
            if let Some(selection) = catalog.resolved_errand_selection(None).await {
                return Some(selection);
            }
        }
        None
    }

    pub(crate) fn normalize_selection(
        &self,
        selection: &AgentSelection,
    ) -> Result<AgentSelection, String> {
        // A Routing Tier is refused here on a Model that can never take one. On
        // one that can, whether it can be had is the Provider's to say when a
        // Turn claims it, and what it says fails no Turn, so one this catalog
        // no longer offers is carried to it instead.
        let tier = selection
            .options
            .iter()
            .find(|option| option.is_routing_tier())
            .cloned();
        if let Some(tier) = &tier
            && !self.takes_routing_tier(selection)
        {
            return Err(AgentSelectionMaterializationError::UnknownOption {
                option: tier.id.clone(),
            }
            .to_string());
        }
        let Some(model) = self.cached_models(&selection.provider).and_then(|models| {
            models
                .iter()
                .find(|model| model.id == selection.model)
                .cloned()
        }) else {
            return Ok(selection.clone());
        };
        let mut normalized = model
            .materialize_agent_selection(Some(&selection.clone().without_routing_tier()))
            .map_err(|error| error.to_string())?;
        normalized
            .options
            .extend(tier.filter(|tier| !routes_anyway(&model, tier)));
        Ok(normalized)
    }

    /// `selection`, chosen on whichever machine, as this Server offers it:
    /// without the options its Model does not take here, and `None` where its
    /// Provider's catalog lists no such Model.
    pub(crate) fn offered(&self, mut selection: AgentSelection) -> Option<AgentSelection> {
        self.cached_models(&selection.provider)?
            .iter()
            .find(|model| model.id == selection.model)?;
        let chosen = std::mem::take(&mut selection.options);
        for option in chosen {
            let mut with = selection.clone();
            with.options.push(option);
            if self.normalize_selection(&with).is_ok() {
                selection = with;
            }
        }
        self.normalize_selection(&selection).ok()
    }

    /// `selection` naming no Mode, an ACP Provider's option some of whose
    /// values relax what it asks permission for (ADR-0093). Where the catalog
    /// does not list the Model of an ACP Provider's, none of its options can
    /// be told from one, so it names none at all.
    pub(crate) fn without_mode(&self, mut selection: AgentSelection) -> AgentSelection {
        let listed = self
            .cached_models(&selection.provider)
            .and_then(|models| models.into_iter().find(|model| model.id == selection.model));
        match listed {
            Some(model) => selection.options.retain(|selected| {
                !model.options.iter().any(|offered| {
                    offered.id == selected.id && offered.role == ModelOptionRole::Mode
                })
            }),
            None if self.is_acp(&selection.provider) => selection.options.clear(),
            None => {}
        }
        selection
    }

    fn is_acp(&self, provider: &ProviderId) -> bool {
        self.reconcile_and_begin_discovery()
            .iter()
            .find(|catalog| &catalog.provider == provider)
            .is_some_and(|catalog| catalog.runtime.kind() == ProviderKind::Acp)
    }

    /// `selection` in the form the user's own choice of it takes: with no
    /// Routing Tier where the one it names is the tier its Model routes on
    /// anyway. A Provider saying what a Turn ran under may name that tier
    /// where the user choosing it names none, and the two are one choice.
    /// Unchanged where the catalog does not list its Model. Reads only the
    /// cached Models, never waiting on a discovery.
    pub(crate) fn without_default_routing_tier(&self, selection: AgentSelection) -> AgentSelection {
        let Some(tier) = selection
            .options
            .iter()
            .find(|option| option.is_routing_tier())
        else {
            return selection;
        };
        let default = self
            .cached_models(&selection.provider)
            .and_then(|models| models.into_iter().find(|model| model.id == selection.model))
            .is_some_and(|model| routes_anyway(&model, tier));
        if default {
            selection.without_routing_tier()
        } else {
            selection
        }
    }

    fn takes_routing_tier(&self, selection: &AgentSelection) -> bool {
        self.reconcile_and_begin_discovery()
            .iter()
            .find(|catalog| catalog.provider == selection.provider)
            .is_some_and(|catalog| catalog.runtime.takes_routing_tier(&selection.model))
    }

    fn cached_models(&self, provider: &ProviderId) -> Option<Vec<ModelDescriptor>> {
        self.reconcile_and_begin_discovery()
            .iter()
            .find(|catalog| &catalog.provider == provider)?
            .state
            .lock()
            .expect("Model catalog lock is not poisoned")
            .models
            .clone()
    }
}

impl ProviderCatalog {
    /// Whether the user has left this Provider on. Everything that would
    /// consult the runtime asks here first.
    fn is_enabled(&self) -> bool {
        self.runtime.is_enabled(&self.settings.borrow().settings)
    }

    /// Whether a client is told of this Provider: any but one Shaman merely
    /// found on this machine that the user has not turned on.
    fn is_published(&self) -> bool {
        self.runtime.source() != ProviderSource::AutoDetected || self.is_enabled()
    }

    /// Follows a change of the Settings: a Provider turned back on is asked
    /// for its Models, one whose catalog depends on a Setting that changed
    /// follows it, and the answer is whether what a client is told of this
    /// Provider may have changed.
    fn follow_settings(&self) -> bool {
        let enabled = self.is_enabled();
        let catalog_settings = self.catalog_settings_fingerprint();
        let approval_posture = self.approval_posture();
        let mut followed = self
            .followed
            .lock()
            .expect("Model catalog lock is not poisoned");
        let mut turned = false;
        if enabled && !followed.enabled {
            self.begin_refresh();
        }
        turned |= enabled != followed.enabled;
        followed.enabled = enabled;
        if catalog_settings != followed.catalog_settings {
            self.follow_catalog_settings();
            turned = true;
        }
        followed.catalog_settings = catalog_settings;
        turned |= approval_posture != followed.approval_posture;
        followed.approval_posture = approval_posture;
        turned
    }

    fn catalog_settings_fingerprint(&self) -> u64 {
        self.runtime
            .catalog_settings_fingerprint(&self.settings.borrow().settings)
    }

    /// The Approval Posture this Server's Settings currently give for this
    /// Provider, where the Provider has one.
    fn approval_posture(&self) -> Option<ApprovalPosture> {
        ApprovalPosture::for_provider(
            &self.provider,
            Some(self.runtime.kind()),
            &self.settings.borrow().settings,
        )
    }

    /// `models` as the Settings in force let this Provider offer them.
    fn offered(&self, models: Vec<ModelDescriptor>) -> Vec<ModelDescriptor> {
        self.runtime
            .models_offered_under(models, &self.settings.borrow().settings)
    }

    /// Answers a change of a Setting this catalog depends on: what it no longer
    /// lets the Provider offer goes at once, and the Provider is asked what it
    /// offers now — after the discovery already running, which answers for the
    /// Setting as it was. A Provider the user has off is not asked, here as
    /// anywhere: turning it on asks it.
    fn follow_catalog_settings(&self) {
        let mut state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        state.models = state.models.take().map(|models| self.offered(models));
        if !self.is_enabled() {
            return;
        }
        if state.refreshing {
            state.rediscover = true;
        } else {
            self.begin_refresh_locked(&mut state);
        }
    }

    /// What a Provider the user turned off reports: no Models, because none
    /// were asked for. Whatever it discovered before a disable stays cached, so
    /// a disable/enable round-trip costs nothing — it is simply not on offer
    /// while the Provider is off.
    fn disabled_catalog(&self) -> ProviderModelCatalog {
        ProviderModelCatalog {
            provider: self.provider.clone(),
            display_name: self.display_name.clone(),
            models: Vec::new(),
            status: ProviderCatalogStatus::Disabled,
            approval_posture: self.approval_posture(),
            kind: Some(self.runtime.kind()),
            capabilities: Some(self.runtime.capabilities()),
        }
    }

    /// The selection this Provider's cached default Model makes, or nothing
    /// while the Provider cannot be used or the user has turned it off.
    fn default_selection(&self) -> Option<AgentSelection> {
        if !self.is_enabled() {
            return None;
        }
        let state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        if state.is_unavailable() {
            return None;
        }
        default_model(state.models.as_ref()?).map(ModelDescriptor::default_agent_selection)
    }

    /// The Agent Selection an Errand at this Provider runs under, resolved
    /// against the Models it is serving right now. It is named for the
    /// resolution rather than the declaration because the two differ: what the
    /// runtime declares is one input, and a Provider that has withdrawn it
    /// answers here with its default Model instead.
    ///
    /// A catalog already discovered is never refreshed for an Errand's sake.
    /// One never discovered is loaded, because the alternative is that every
    /// Errand asked before a client first listed Models resolves against an
    /// empty catalog and is skipped.
    ///
    /// Enablement is deliberately not read here, unlike in
    /// [`Self::default_selection`]: a Provider the user turned off is refused
    /// where the Errand is run, which is the one place that can say so, and
    /// discovery declines to consult it either way. A Provider that is off
    /// therefore either resolves a Selection and is refused by name, or — never
    /// having been discovered — offers no Model, which is what a Provider that
    /// is off does.
    async fn resolved_errand_selection(
        &self,
        pinned: Option<&AgentSelection>,
    ) -> Option<AgentSelection> {
        self.discover_once().await;
        // A Selection the user pinned stands in front of the Provider's own
        // declaration outright rather than beside it: the Provider declares
        // what it would choose, and the user has said otherwise.
        let declared = pinned.cloned().or_else(|| self.runtime.errand_selection());
        let state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        if state.is_unavailable() {
            return None;
        }
        errand_selection_in(state.models.as_ref()?, declared)
    }

    /// Asks this Provider for its Models if it has never been asked. A Provider
    /// the user has turned off is not asked at all, here as anywhere.
    async fn discover_once(&self) {
        if self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned")
            .models
            .is_some()
        {
            return;
        }
        self.refresh().await;
    }

    async fn known(&self) -> ProviderModelCatalog {
        if !self.is_enabled() {
            return self.disabled_catalog();
        }
        let answered_live = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned")
            .discovered_live;
        if !answered_live {
            // Joins a first discovery already in flight rather than
            // beginning another.
            return self.refresh().await;
        }
        self.current()
    }

    async fn list(&self) -> ProviderModelCatalog {
        if !self.is_enabled() {
            return self.disabled_catalog();
        }
        {
            let mut state = self
                .state
                .lock()
                .expect("Model catalog lock is not poisoned");
            if state.models.is_some() {
                self.begin_refresh_locked(&mut state);
                let status = catalog_status(&state);
                return self.snapshot(&state, status);
            }
        }
        self.refresh().await
    }

    async fn refresh(&self) -> ProviderModelCatalog {
        if !self.is_enabled() {
            return self.disabled_catalog();
        }
        let mut generation = self.generation.subscribe();
        self.begin_refresh();
        loop {
            {
                let state = self
                    .state
                    .lock()
                    .expect("Model catalog lock is not poisoned");
                if !state.refreshing {
                    // Snapshot under the same lock acquisition that observed the
                    // settled refresh, so a concurrent `begin_refresh` cannot turn
                    // the status we waited for back into `Refreshing`.
                    let status = catalog_status(&state);
                    return self.snapshot(&state, status);
                }
            }
            if generation.changed().await.is_err() {
                return self.current();
            }
        }
    }

    /// Asks this catalog's Provider what it offers where its catalog waits
    /// for a reader to, and the user has it on: one turned off is asked as it
    /// is turned on instead.
    fn begin_refresh_if_awaiting_reader(&self) {
        if !self.is_enabled() {
            return;
        }
        let mut state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        if state.awaiting_reader {
            self.begin_refresh_locked(&mut state);
        }
    }

    fn begin_refresh(&self) {
        let mut state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        self.begin_refresh_locked(&mut state);
    }

    fn begin_refresh_locked(&self, state: &mut CatalogState) {
        if state.refreshing {
            return;
        }
        state.refreshing = true;
        state.awaiting_reader = false;
        let catalog = self.clone();
        tokio::spawn(async move { catalog.discover().await });
    }

    async fn discover(&self) {
        while self.discover_settling().await {}
    }

    /// One discovery, answering whether a change of the Settings it ran under
    /// owes another.
    async fn discover_settling(&self) -> bool {
        let answer = self.runtime.list_models().await;
        let mut state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        // Learned over what the catalog holds now, after the Provider answered: what a Session
        // taught it while the discovery ran is learned over, never lost.
        let previous = state.real_models();
        let result = answer.and_then(|discovery| self.admitted(previous.as_deref(), discovery));
        // What to remember is decided under the lock and written after it: a memory is whatever
        // the caller made it, and it must never run under the catalog's own lock.
        let remembered = match (&self.remember, &result) {
            // A stand-in is never remembered: the next process asks again.
            (Some(_), Ok(Admitted::Models(discovery))) if !discovery.stand_in => {
                Some(self.remembered(discovery))
            }
            _ => None,
        };
        match result {
            // A Provider naming no Model for the moment leaves the Models it
            // named before where they are.
            Ok(Admitted::Kept) => state.failure = None,
            Ok(Admitted::Models(discovery)) => {
                state.models = Some(discovery.models);
                state.stand_in = discovery.stand_in;
                state.warning = discovery.warning;
                state.failure = None;
            }
            Err(error) => {
                // The Providers tab shows the failure to whoever is looking; the Log keeps it for
                // whoever is not, since a Provider that cannot list its Models cannot be used. A
                // condition the user fixes outside Shaman is logged by its reason alone: what the
                // Provider said about its credentials is for that user, never for the Log
                // (ADR-0008).
                match error.unavailability() {
                    Some(reason) => tracing::warn!(
                        provider = %self.provider,
                        reason = reason.label(),
                        "Provider unavailable"
                    ),
                    None => {
                        tracing::warn!(provider = %self.provider, "Model discovery failed: {error}");
                    }
                }
                state.failure = Some(CatalogFailure {
                    message: error.to_string(),
                    unavailable: error.unavailability_with_fix().map(|(reason, fix)| {
                        CatalogUnavailability {
                            reason,
                            fix: fix.to_owned(),
                        }
                    }),
                });
            }
        }
        state.refreshing = std::mem::take(&mut state.rediscover);
        state.discovered_live = true;
        let rediscover = state.refreshing;
        drop(state);
        if let (Some(remember), Some(remembered)) = (&self.remember, remembered) {
            remember(remembered);
        }
        self.generation.send_modify(|generation| *generation += 1);
        self.changes.send_modify(|changes| *changes += 1);
        rediscover
    }

    /// `discovery` as this catalog serves it after holding `previous`, the
    /// real Models it held, where any: checked as every catalog is, learned
    /// over them where the Provider learns lazily, and not served at all where
    /// it only stands in for Models they name.
    fn admitted(
        &self,
        previous: Option<&[ModelDescriptor]>,
        mut discovery: ProviderModelDiscovery,
    ) -> Result<Admitted, ProviderError> {
        let previous = previous.filter(|models| !models.is_empty());
        if discovery.stand_in && previous.is_some() {
            return Ok(Admitted::Kept);
        }
        if let Some(fully_known) = &discovery.fully_known {
            if let Some(previous) = previous {
                discovery.models = learn(previous, discovery.models, fully_known);
            }
            // A lazy learner whose answer names no default, as a Session's never does, and that
            // had none to keep, defaults to the first Model it offers.
            if !discovery.models.iter().any(|model| model.is_default)
                && let Some(first) = discovery.models.first_mut()
            {
                first.is_default = true;
            }
        }
        admissible_discovery(&self.provider, &discovery.models)?;
        discovery.models = self.offered(discovery.models);
        Ok(Admitted::Models(discovery))
    }

    fn remembered(&self, discovery: &ProviderModelDiscovery) -> RememberedProviderCatalog {
        RememberedProviderCatalog {
            provider: self.provider.clone(),
            models: discovery.models.clone(),
            warning: discovery.warning.clone(),
            discovered_at: SessionTimestamp::now(),
        }
    }

    /// Takes in what the Provider learned of its Models while a Session ran,
    /// as a discovery's answer is taken in, and remembers it. Asks the
    /// Provider nothing.
    fn learn(&self, discovery: ProviderModelDiscovery) {
        let previous = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned")
            .real_models();
        let discovery = match self.admitted(previous.as_deref(), discovery) {
            Ok(Admitted::Models(discovery)) => discovery,
            Ok(Admitted::Kept) => return,
            Err(error) => {
                tracing::warn!(
                    provider = %self.provider,
                    "passed over Models a Session learned: {error}"
                );
                return;
            }
        };
        let remembered = self
            .remember
            .as_ref()
            .filter(|_| !discovery.stand_in)
            .map(|_| self.remembered(&discovery));
        {
            let mut state = self
                .state
                .lock()
                .expect("Model catalog lock is not poisoned");
            state.models = Some(discovery.models);
            state.stand_in = discovery.stand_in;
        }
        if let (Some(remember), Some(remembered)) = (&self.remember, remembered) {
            remember(remembered);
        }
        self.changes.send_modify(|changes| *changes += 1);
    }

    /// What this Provider serves right now, or the disabled catalog while the
    /// user has it off. Asks nothing of the Provider either way.
    fn current_or_disabled(&self) -> ProviderModelCatalog {
        if !self.is_enabled() {
            return self.disabled_catalog();
        }
        self.current()
    }

    fn current(&self) -> ProviderModelCatalog {
        let state = self
            .state
            .lock()
            .expect("Model catalog lock is not poisoned");
        let status = catalog_status(&state);
        self.snapshot(&state, status)
    }

    fn snapshot(
        &self,
        state: &CatalogState,
        status: ProviderCatalogStatus,
    ) -> ProviderModelCatalog {
        ProviderModelCatalog {
            provider: self.provider.clone(),
            display_name: self.display_name.clone(),
            models: state.models.clone().unwrap_or_default(),
            status,
            approval_posture: self.approval_posture(),
            kind: Some(self.runtime.kind()),
            capabilities: Some(self.runtime.capabilities()),
        }
    }
}

/// `fresh`, the Models a Provider offers now, learned over `previous`, what the catalog held
/// before: `fresh` says which Models there are and in what order, and every option of each Model
/// in `fully_known`; every other Model keeps whatever options it was taught before that `fresh`
/// does not teach it again, unless one would take a role `fresh` gives another. An option taught
/// again keeps the default it had, where that is still one of its choices, so what one session
/// chose never becomes every session's default.
fn learn(
    previous: &[ModelDescriptor],
    fresh: Vec<ModelDescriptor>,
    fully_known: &[ModelId],
) -> Vec<ModelDescriptor> {
    // Only a discovery says which Model is the Provider's default; one naming none, as what a
    // Session teaches never does, keeps the default the catalog held.
    let names_default = fresh.iter().any(|model| model.is_default);
    fresh
        .into_iter()
        .map(|mut model| {
            let Some(before) = previous.iter().find(|before| before.id == model.id) else {
                return model;
            };
            if !names_default {
                model.is_default = before.is_default;
            }
            for option in &mut model.options {
                if let Some(earlier) = before
                    .options
                    .iter()
                    .find(|earlier| earlier.id == option.id)
                {
                    keep_default(option, earlier);
                }
            }
            if !fully_known.contains(&model.id) {
                let kept: Vec<ModelOptionDescriptor> = before
                    .options
                    .iter()
                    .filter(|earlier| {
                        !model.options.iter().any(|option| {
                            option.id == earlier.id
                                || (earlier.role != ModelOptionRole::Other
                                    && option.role == earlier.role)
                        })
                    })
                    .cloned()
                    .collect();
                // Taught earlier, so listed first, in the order it was taught.
                let mut options = kept;
                options.append(&mut model.options);
                model.options = options;
            }
            model
        })
        .collect()
}

fn keep_default(option: &mut ModelOptionDescriptor, earlier: &ModelOptionDescriptor) {
    match (&mut option.kind, &earlier.kind) {
        (
            ModelOptionKind::Select { choices, default },
            ModelOptionKind::Select {
                default: earlier_default,
                ..
            },
        ) if choices.iter().any(|choice| choice.id == *earlier_default) => {
            *default = earlier_default.clone();
        }
        (
            ModelOptionKind::Toggle { default },
            ModelOptionKind::Toggle {
                default: earlier_default,
            },
        ) => *default = *earlier_default,
        _ => {}
    }
}

/// The checks every catalog must pass before it is served, whether a Provider
/// just answered with it or it was remembered from an earlier process.
fn admissible_discovery(
    provider: &ProviderId,
    models: &[ModelDescriptor],
) -> Result<(), ProviderError> {
    validate_models(models)?;
    if models.iter().any(|model| &model.provider != provider) {
        return Err(ProviderError::new(format!(
            "Provider `{provider}` returned a Model owned by another Provider"
        )));
    }
    Ok(())
}

/// The Model a Provider serves as its default, and nothing when it serves no
/// default.
fn default_model(models: &[ModelDescriptor]) -> Option<&ModelDescriptor> {
    models.iter().find(|model| model.is_default)
}

/// The Agent Selection an Errand runs under, given what a Provider is serving
/// and what — if anything — it declares its Errands run at.
///
/// The declaration is tried first and the Provider's default Model stands in
/// for one the catalog will not honor. The default has to be a Model the
/// Provider can actually run: falling back exists so an Errand still gets an
/// answer, and a Model the Provider is serving but cannot run is no better a
/// fallback than one that has gone. With neither, there is nothing to run an
/// Errand at and whoever asked for it gives up rather than guessing.
fn errand_selection_in(
    models: &[ModelDescriptor],
    declared: Option<AgentSelection>,
) -> Option<AgentSelection> {
    declared
        .and_then(|declared| admitted_selection(models, &declared))
        .or_else(|| {
            default_model(models)
                .filter(|model| model.availability == ModelAvailability::Available)
                .map(ModelDescriptor::default_agent_selection)
        })
}

/// A declared Errand Selection as the live catalog admits it: the declared
/// Model's own Option defaults with the declaration laid over the top, so a
/// runtime declares the one Option it has something to say about — the least
/// effort it publishes — and takes the Model's defaults for the rest.
///
/// A declaration the catalog cannot honor in full is not honored at all, and
/// gives way to the Provider's default Model. An Errand Selection is declared
/// as a whole and for cheapness, so a Model that has been withdrawn, an Option
/// it no longer carries, and a choice it no longer offers all mean the same
/// thing: this is no longer the Selection the Provider vouched for.
fn admitted_selection(
    models: &[ModelDescriptor],
    declared: &AgentSelection,
) -> Option<AgentSelection> {
    let model = models
        .iter()
        .find(|model| model.provider == declared.provider && model.id == declared.model)?;
    if model.availability != ModelAvailability::Available {
        return None;
    }
    // An Errand never runs under an option only the user chooses, whatever the declaration names.
    let mut options = declared
        .clone()
        .without_the_users_own_options(model)
        .options;
    for default in model.default_agent_selection().options {
        if !options.iter().any(|option| option.id == default.id) {
            options.push(default);
        }
    }
    model
        .materialize_agent_selection(Some(&AgentSelection {
            provider: model.provider.clone(),
            model: model.id.clone(),
            options,
        }))
        .ok()
}

impl CatalogState {
    fn is_unavailable(&self) -> bool {
        self.failure
            .as_ref()
            .is_some_and(|failure| failure.unavailable.is_some())
    }
}

fn catalog_status(state: &CatalogState) -> ProviderCatalogStatus {
    match (&state.models, &state.failure, state.refreshing) {
        // Unavailability outranks every other status, a refresh in flight
        // included: whatever Models the Provider served before, none of them
        // can be used until the user fixes the condition, and a client that
        // heard `Refreshing` in the meantime would offer them for the length of
        // the re-check.
        (
            _,
            Some(CatalogFailure {
                message,
                unavailable: Some(CatalogUnavailability { reason, fix }),
            }),
            _,
        ) => ProviderCatalogStatus::Unavailable {
            reason: *reason,
            message: message.clone(),
            fix: fix.clone(),
        },
        (_, _, true) => ProviderCatalogStatus::Refreshing,
        (Some(_), Some(failure), false) => ProviderCatalogStatus::Stale {
            message: failure.message.clone(),
        },
        (Some(_), None, false) => match &state.warning {
            Some(message) => ProviderCatalogStatus::Warning {
                message: message.clone(),
            },
            None => ProviderCatalogStatus::Fresh,
        },
        (None, Some(failure), false) => ProviderCatalogStatus::Failed {
            message: failure.message.clone(),
        },
        (None, None, false) => ProviderCatalogStatus::Failed {
            message: "Model catalog has not been loaded".to_owned(),
        },
    }
}

/// Whether `tier` is the Routing Tier `model` routes on anyway: no choice,
/// so a Selection naming it names none, and nothing later has to tell it was
/// taken away.
fn routes_anyway(model: &ModelDescriptor, tier: &ModelOptionSelection) -> bool {
    model
        .options
        .iter()
        .any(|option| option.id == tier.id && option.default_selection() == *tier)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::{
        protocol::{
            ModelAvailability, ModelId, ModelOptionChoice, ModelOptionChoiceId,
            ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole,
            ModelOptionSelection, ModelOptionValue,
        },
        provider::{
            ProviderFuture, ProviderModelDiscovery, ProviderSessionConnection,
            ProviderSessionRequest,
        },
    };

    /// Serves one good catalog, then fails every later refresh.
    struct FailingAfterFirstRuntime {
        calls: AtomicUsize,
        failure: ProviderError,
    }

    impl FailingAfterFirstRuntime {
        fn new() -> Self {
            Self::failing_with(ProviderError::new("temporary catalog outage"))
        }

        /// Fails every later refresh with `failure` rather than the plain outage.
        fn failing_with(failure: ProviderError) -> Self {
            Self {
                calls: AtomicUsize::new(0),
                failure,
            }
        }
    }

    impl ProviderRuntime for FailingAfterFirstRuntime {
        fn provider_id(&self) -> ProviderId {
            ProviderId::new("stub")
        }

        fn display_name(&self) -> &str {
            "Stub"
        }

        fn source(&self) -> ProviderSource {
            ProviderSource::Manual
        }

        fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            let failure = self.failure.clone();
            Box::pin(async move {
                if call == 0 {
                    return Ok(ProviderModelDiscovery::new(vec![ModelDescriptor {
                        provider: ProviderId::new("stub"),
                        id: ModelId::new("stub-model"),
                        display_name: "Stub".to_owned(),
                        description: String::new(),
                        is_default: true,
                        availability: ModelAvailability::Available,
                        options: Vec::new(),
                        details: Default::default(),
                    }]));
                }
                Err(failure)
            })
        }

        fn start_session(
            &self,
            _request: ProviderSessionRequest,
        ) -> ProviderFuture<'_, ProviderSessionConnection> {
            unimplemented!("catalog tests never start Sessions")
        }

        fn run_errand(
            &self,
            _errand: crate::provider::ProviderErrand,
        ) -> crate::provider::ErrandFuture<'_> {
            unimplemented!("catalog tests never run Errands")
        }

        fn errand_selection(&self) -> Option<AgentSelection> {
            None
        }

        fn shutdown(&self) -> ProviderFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    /// What the fake below offers on its one Model, a Routing Tier of `high` and `low`.
    fn routing_tier() -> ModelOptionDescriptor {
        ModelOptionDescriptor {
            role: ModelOptionRole::RoutingTier,
            ..select_option(
                crate::protocol::ROUTING_TIER_OPTION_ID,
                vec![
                    choice("low", ModelAvailability::Available),
                    choice("high", ModelAvailability::Available),
                    choice("closed", ModelAvailability::Unavailable),
                ],
                "low",
            )
        }
    }

    fn tiered_model(options: Vec<ModelOptionDescriptor>) -> ModelDescriptor {
        ModelDescriptor {
            options,
            ..conversing_model(ModelAvailability::Available)
        }
    }

    fn tier_setting(on: bool) -> SettingsSnapshot {
        let mut snapshot = SettingsSnapshot::default();
        snapshot.settings.provider.copilot.fusion_tiers = on;
        snapshot
    }

    /// A Provider that offers a Routing Tier only under a Setting, as the Setting stood when each
    /// discovery began, which can be held in flight.
    struct TierGatedRuntime {
        calls: AtomicUsize,
        offering: AtomicBool,
        hold: tokio::sync::Semaphore,
    }

    impl TierGatedRuntime {
        fn new(offering: bool, held: bool) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                offering: AtomicBool::new(offering),
                hold: tokio::sync::Semaphore::new(if held {
                    0
                } else {
                    tokio::sync::Semaphore::MAX_PERMITS
                }),
            })
        }
    }

    impl ProviderRuntime for TierGatedRuntime {
        fn provider_id(&self) -> ProviderId {
            ProviderId::new("stub")
        }

        fn display_name(&self) -> &str {
            "Stub"
        }

        fn source(&self) -> ProviderSource {
            ProviderSource::Manual
        }

        fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let offering = self.offering.load(Ordering::SeqCst);
            Box::pin(async move {
                drop(self.hold.acquire().await.expect("the hold stays open"));
                Ok(ProviderModelDiscovery::new(vec![tiered_model(
                    if offering {
                        vec![routing_tier()]
                    } else {
                        Vec::new()
                    },
                )]))
            })
        }

        fn start_session(
            &self,
            _request: ProviderSessionRequest,
        ) -> ProviderFuture<'_, ProviderSessionConnection> {
            unimplemented!("catalog tests never start Sessions")
        }

        fn run_errand(
            &self,
            _errand: crate::provider::ProviderErrand,
        ) -> crate::provider::ErrandFuture<'_> {
            unimplemented!("catalog tests never run Errands")
        }

        fn errand_selection(&self) -> Option<AgentSelection> {
            None
        }

        fn shutdown(&self) -> ProviderFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }

        fn apply_settings(&self, settings: &crate::protocol::EffectiveSettings) {
            self.offering
                .store(settings.provider.copilot.fusion_tiers, Ordering::SeqCst);
        }

        fn takes_routing_tier(&self, model: &ModelId) -> bool {
            model.as_str() == "conversing"
        }

        fn catalog_settings_fingerprint(
            &self,
            settings: &crate::protocol::EffectiveSettings,
        ) -> u64 {
            u64::from(settings.provider.copilot.fusion_tiers)
        }

        fn models_offered_under(
            &self,
            mut models: Vec<ModelDescriptor>,
            settings: &crate::protocol::EffectiveSettings,
        ) -> Vec<ModelDescriptor> {
            if !settings.provider.copilot.fusion_tiers {
                for model in &mut models {
                    model
                        .options
                        .retain(|option| option.role != ModelOptionRole::RoutingTier);
                }
            }
            models
        }
    }

    fn offered_options(service: &ModelCatalogService) -> usize {
        service.current().providers[0].models[0].options.len()
    }

    async fn settled_catalog(service: &ModelCatalogService) -> ProviderCatalogStatus {
        let mut changes = service.subscribe();
        loop {
            let status = service.current().providers[0].status.clone();
            if status != ProviderCatalogStatus::Refreshing {
                return status;
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
                .await
                .expect("the catalog settles")
                .expect("the catalog lives on");
        }
    }

    fn remembered_with(options: Vec<ModelOptionDescriptor>) -> CatalogMemory {
        CatalogMemory {
            remembered: vec![RememberedProviderCatalog {
                provider: ProviderId::new("stub"),
                models: vec![tiered_model(options)],
                warning: None,
                discovered_at: SessionTimestamp(1),
            }],
            remember: None,
        }
    }

    /// The Setting went off while Shaman was down: the catalog remembered from when it was on offers
    /// nothing it has since taken away, not even until the first discovery.
    #[tokio::test]
    async fn a_remembered_catalog_offers_nothing_a_setting_has_since_taken_away() {
        let (_settings, settings_rx) = watch::channel(tier_setting(false));
        let runtime = TierGatedRuntime::new(false, false);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            remembered_with(vec![routing_tier()]),
        );

        assert_eq!(offered_options(&service), 0);
        assert_eq!(
            service
                .default_selection()
                .map(|selection| selection.options),
            Some(Vec::new()),
            "nor does the default a fresh Landing starts from name it"
        );
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 0);
    }

    /// The Setting came on while Shaman was down: no one has to ask for a refresh to be offered what
    /// it makes available, because the first client to connect brings the first discovery.
    #[tokio::test]
    async fn a_remembered_catalog_shows_what_a_setting_has_since_made_available_once_a_client_connects()
     {
        let (_settings, settings_rx) = watch::channel(tier_setting(true));
        let runtime = TierGatedRuntime::new(true, false);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            remembered_with(Vec::new()),
        );
        assert_eq!(offered_options(&service), 0);

        service.warm();
        settled_catalog(&service).await;

        assert_eq!(offered_options(&service), 1);
    }

    #[tokio::test]
    async fn turning_the_setting_on_or_off_asks_the_provider_again() {
        let (settings, settings_rx) = watch::channel(tier_setting(false));
        let runtime = TierGatedRuntime::new(false, false);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        service.refresh().await;
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);

        let mut changes = service.subscribe();
        changes.mark_unchanged();
        runtime.apply_settings(&tier_setting(true).settings);
        settings.send_replace(tier_setting(true));
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while offered_options_if_any(&service) != 1 {
            assert!(tokio::time::Instant::now() < deadline, "no tier arrived");
            tokio::time::timeout_at(deadline, changes.changed())
                .await
                .expect("the catalog changes")
                .expect("the catalog lives on");
        }
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);

        settings.send_replace(tier_setting(false));
        runtime.apply_settings(&tier_setting(false).settings);
        while offered_options_if_any(&service) != 0 {
            assert!(tokio::time::Instant::now() < deadline, "the tier stayed");
            tokio::time::timeout_at(deadline, changes.changed())
                .await
                .expect("the catalog changes")
                .expect("the catalog lives on");
        }
    }

    fn offered_options_if_any(service: &ModelCatalogService) -> usize {
        service.current().providers[0]
            .models
            .first()
            .map_or(0, |model| model.options.len())
    }

    /// A change of any other Setting costs no discovery.
    #[tokio::test]
    async fn a_change_of_a_setting_the_catalog_does_not_depend_on_asks_nothing() {
        let (settings, settings_rx) = watch::channel(tier_setting(true));
        let runtime = TierGatedRuntime::new(true, false);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        service.refresh().await;

        settings.send_modify(|snapshot| snapshot.settings.provider.copilot.enabled = true);
        tokio::task::yield_now().await;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
    }

    /// A discovery under the Setting as it was, still running when the Setting turns, answers for
    /// a Setting no longer in force, so the Provider is asked again rather than trusted.
    #[tokio::test]
    async fn a_discovery_in_flight_when_the_setting_turns_on_does_not_leave_the_tiers_hidden() {
        let (settings, settings_rx) = watch::channel(tier_setting(false));
        let runtime = TierGatedRuntime::new(false, true);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        service.warm();
        while runtime.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }

        runtime.apply_settings(&tier_setting(true).settings);
        settings.send_replace(tier_setting(true));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        runtime
            .hold
            .add_permits(tokio::sync::Semaphore::MAX_PERMITS / 2);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while runtime.calls.load(Ordering::SeqCst) < 2
            || service.current().providers[0].status == ProviderCatalogStatus::Refreshing
        {
            assert!(tokio::time::Instant::now() < deadline, "not asked again");
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert_eq!(offered_options(&service), 1);
    }

    #[tokio::test]
    async fn a_discovery_in_flight_when_the_setting_turns_off_does_not_bring_the_tiers_back() {
        let (settings, settings_rx) = watch::channel(tier_setting(true));
        let runtime = TierGatedRuntime::new(true, true);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        service.warm();
        while runtime.calls.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }

        runtime.apply_settings(&tier_setting(false).settings);
        settings.send_replace(tier_setting(false));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        runtime
            .hold
            .add_permits(tokio::sync::Semaphore::MAX_PERMITS / 2);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        while runtime.calls.load(Ordering::SeqCst) < 2
            || service.current().providers[0].status == ProviderCatalogStatus::Refreshing
        {
            assert!(tokio::time::Instant::now() < deadline, "not asked again");
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert_eq!(offered_options(&service), 0);
    }

    /// An Errand never runs on a Routing Tier, which only the user chooses, and a Provider's
    /// fallback or a pin naming one still gets an answer on plain Models.
    #[test]
    fn an_errand_never_runs_under_a_routing_tier() {
        let tiered = tiered_model(vec![routing_tier()]);
        let plain = AgentSelection {
            provider: ProviderId::new("stub"),
            model: ModelId::new("conversing"),
            options: Vec::new(),
        };
        assert_eq!(
            errand_selection_in(std::slice::from_ref(&tiered), None),
            Some(plain.clone()),
            "the Provider's default Model, whose default tier stays out"
        );
        assert_eq!(
            errand_selection_in(
                std::slice::from_ref(&tiered),
                Some(AgentSelection {
                    options: vec![chosen(crate::protocol::ROUTING_TIER_OPTION_ID, "high")],
                    ..plain.clone()
                })
            ),
            Some(plain.clone()),
            "a pin naming a tier on a Model that offers one"
        );
        assert_eq!(
            errand_selection_in(
                &[tiered_model(Vec::new())],
                Some(AgentSelection {
                    options: vec![chosen(crate::protocol::ROUTING_TIER_OPTION_ID, "high")],
                    ..plain.clone()
                })
            ),
            Some(plain),
            "a pin naming a tier on a Model no longer offering one is the same Model"
        );
    }

    /// An Errand never runs under an ACP Provider's `mode` either, which only the user chooses,
    /// whatever ID its Provider gives it: a pin naming one runs under the Provider's own default.
    #[test]
    fn an_errand_never_runs_under_a_mode() {
        let mode = ModelOptionDescriptor {
            role: ModelOptionRole::Mode,
            ..select_option(
                "approval_mode",
                vec![
                    choice("default", ModelAvailability::Available),
                    choice("yolo", ModelAvailability::Available),
                ],
                "default",
            )
        };
        let plain = AgentSelection {
            provider: ProviderId::new("stub"),
            model: ModelId::new("conversing"),
            options: Vec::new(),
        };
        assert_eq!(
            errand_selection_in(
                &[tiered_model(vec![mode])],
                Some(AgentSelection {
                    options: vec![chosen("approval_mode", "yolo")],
                    ..plain.clone()
                })
            ),
            Some(plain),
            "a pin naming a mode on a Model that offers one"
        );
    }

    fn normalizing_service(
        options: Vec<ModelOptionDescriptor>,
    ) -> (ModelCatalogService, watch::Sender<SettingsSnapshot>) {
        let (settings, settings_rx) = watch::channel(tier_setting(true));
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![
                TierGatedRuntime::new(true, false) as Arc<dyn ProviderRuntime>
            ]),
            settings_rx,
            remembered_with(options),
        );
        (service, settings)
    }

    fn selecting(options: Vec<ModelOptionSelection>) -> AgentSelection {
        AgentSelection {
            provider: ProviderId::new("stub"),
            model: ModelId::new("conversing"),
            options,
        }
    }

    /// A tier on a Model no one routes is refused where it is asked for, by a Peer or a stale client
    /// as much as anyone, rather than at the Prompt the Selection then fails.
    #[tokio::test]
    async fn a_selection_naming_a_routing_tier_on_a_model_that_takes_none_is_refused() {
        let names = |model: &str| AgentSelection {
            provider: ProviderId::new("stub"),
            model: ModelId::new(model),
            options: vec![chosen(crate::protocol::ROUTING_TIER_OPTION_ID, "high")],
        };
        let refusal = "Model Option `routing_tier` is unknown";

        let (gated, _settings) = normalizing_service(vec![routing_tier()]);
        assert_eq!(
            gated
                .normalize_selection(&names("unlisted"))
                .err()
                .as_deref(),
            Some(refusal),
            "a Model the catalog does not list takes none either"
        );

        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let takes_none = ModelCatalogService::new(
            ProviderRegistry::new(vec![
                Arc::new(FailingAfterFirstRuntime::new()) as Arc<dyn ProviderRuntime>
            ]),
            settings_rx,
            CatalogMemory {
                remembered: vec![remembered("Stub")],
                remember: None,
            },
        );
        assert_eq!(
            takes_none
                .normalize_selection(&names("stub-model"))
                .err()
                .as_deref(),
            Some(refusal),
            "nor does any Model of a Provider that routes none"
        );
    }

    /// A Selection with no tier on a Model that offers them has chosen none: it is what a Session
    /// from before the Setting holds, and a Subagent's.
    #[tokio::test]
    async fn a_selection_naming_no_routing_tier_stands_on_a_model_that_offers_them() {
        let (service, _settings) = normalizing_service(vec![routing_tier()]);
        assert_eq!(
            service.normalize_selection(&selecting(Vec::new())),
            Ok(selecting(Vec::new()))
        );
    }

    /// A Routing Tier and its ID go together, both ways, so what reads a Selection with no catalog at
    /// hand can tell one by its ID, and nothing else can pass for one.
    #[test]
    fn the_routing_tier_id_and_role_go_together_or_the_catalog_is_refused() {
        let under = |id: &str, role| {
            validate_models(&[tiered_model(vec![ModelOptionDescriptor {
                role,
                ..select_option(id, vec![choice("low", ModelAvailability::Available)], "low")
            }])])
        };
        assert!(
            under(
                crate::protocol::ROUTING_TIER_OPTION_ID,
                ModelOptionRole::RoutingTier
            )
            .is_ok()
        );
        assert!(under("tier", ModelOptionRole::RoutingTier).is_err());
        assert!(
            under(
                crate::protocol::ROUTING_TIER_OPTION_ID,
                ModelOptionRole::Other
            )
            .is_err()
        );
    }

    /// The tier the Provider routes on anyway is no choice, so a Selection naming it names none, and
    /// a fresh Landing starts from none.
    #[tokio::test]
    async fn a_selection_naming_a_models_default_routing_tier_names_none() {
        let (service, _settings) = normalizing_service(vec![routing_tier()]);
        assert_eq!(
            service.normalize_selection(&selecting(vec![chosen(
                crate::protocol::ROUTING_TIER_OPTION_ID,
                "low"
            )])),
            Ok(selecting(Vec::new()))
        );
        assert_eq!(service.default_selection(), Some(selecting(Vec::new())));
    }

    /// Whether a tier can be had is the Provider's to say when a Turn claims it, and what it says
    /// never fails a Turn, so a Selection naming one a catalog does not offer, or marks disabled,
    /// is not refused here on the strength of what the catalog last heard.
    #[tokio::test]
    async fn a_selection_naming_a_routing_tier_the_catalog_does_not_offer_is_left_to_the_provider()
    {
        let names = |tier| selecting(vec![chosen(crate::protocol::ROUTING_TIER_OPTION_ID, tier)]);
        let (offered, _settings) = normalizing_service(vec![routing_tier()]);
        assert_eq!(
            offered.normalize_selection(&names("closed")),
            Ok(names("closed"))
        );
        assert_eq!(
            offered.normalize_selection(&names("gone")),
            Ok(names("gone"))
        );
        let (not_offered, _settings) = normalizing_service(Vec::new());
        assert_eq!(
            not_offered.normalize_selection(&names("high")),
            Ok(names("high"))
        );
        assert!(
            not_offered
                .normalize_selection(&selecting(vec![chosen("other", "high")]))
                .is_err(),
            "any other unknown option is refused as ever"
        );
    }

    fn remembered(display_name: &str) -> RememberedProviderCatalog {
        RememberedProviderCatalog {
            provider: ProviderId::new("stub"),
            models: vec![ModelDescriptor {
                provider: ProviderId::new("stub"),
                id: ModelId::new("stub-model"),
                display_name: display_name.to_owned(),
                description: String::new(),
                is_default: true,
                availability: ModelAvailability::Available,
                options: Vec::new(),
                details: Default::default(),
            }],
            warning: None,
            discovered_at: SessionTimestamp(1),
        }
    }

    /// A runtime declaring itself an ACP Provider that neither steers nor takes images, under
    /// an ID whose Setting turns it off, so its catalog can be read on and off.
    struct DeclaringRuntime;

    impl ProviderRuntime for DeclaringRuntime {
        fn provider_id(&self) -> ProviderId {
            ProviderId::new("codex")
        }

        fn display_name(&self) -> &str {
            "Declaring"
        }

        fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
            Box::pin(async { Ok(ProviderModelDiscovery::new(Vec::new())) })
        }

        fn start_session(
            &self,
            _request: ProviderSessionRequest,
        ) -> ProviderFuture<'_, ProviderSessionConnection> {
            unimplemented!("catalog tests never start Sessions")
        }

        fn run_errand(
            &self,
            _errand: crate::provider::ProviderErrand,
        ) -> crate::provider::ErrandFuture<'_> {
            unimplemented!("catalog tests never run Errands")
        }

        fn errand_selection(&self) -> Option<AgentSelection> {
            None
        }

        fn shutdown(&self) -> ProviderFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }

        fn kind(&self) -> crate::protocol::ProviderKind {
            crate::protocol::ProviderKind::Acp
        }

        fn supports_steer(&self) -> bool {
            false
        }

        fn supports_image_attachments(&self) -> bool {
            false
        }
    }

    /// Every catalog a Provider publishes says which kind it is and what it can do, as its
    /// runtime declares them, whether the user has it on or off.
    #[tokio::test]
    async fn a_published_catalog_carries_the_kind_and_capabilities_its_runtime_declares() {
        use crate::protocol::{ProviderCapabilities, ProviderKind};
        let mut initial = SettingsSnapshot::default();
        initial.settings.provider.codex.enabled = true;
        let (settings, settings_rx) = watch::channel(initial);
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![Arc::new(DeclaringRuntime) as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        let declared = ProviderCapabilities {
            supports_steer: false,
            supports_image_attachments: false,
            ..ProviderCapabilities::default()
        };

        let on = service.current();
        assert_ne!(on.providers[0].status, ProviderCatalogStatus::Disabled);
        assert_eq!(on.providers[0].kind, Some(ProviderKind::Acp));
        assert_eq!(on.providers[0].capabilities, Some(declared.clone()));

        settings.send_modify(|snapshot| snapshot.settings.provider.codex.enabled = false);
        let off = service.current();
        assert_eq!(off.providers[0].status, ProviderCatalogStatus::Disabled);
        assert_eq!(off.providers[0].kind, Some(ProviderKind::Acp));
        assert_eq!(off.providers[0].capabilities, Some(declared));
    }

    #[tokio::test]
    async fn a_remembered_catalog_serves_models_before_any_discovery() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::new());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory {
                remembered: vec![remembered("Remembered Stub")],
                remember: None,
            },
        );

        let catalog = service.current();
        assert_eq!(
            catalog.providers[0].models[0].display_name,
            "Remembered Stub"
        );
        assert_eq!(catalog.providers[0].status, ProviderCatalogStatus::Fresh);
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            service.default_selection().map(|selection| selection.model),
            Some(ModelId::new("stub-model"))
        );
    }

    #[tokio::test]
    async fn the_known_catalog_asks_each_provider_once_per_process_and_never_again() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::new());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );

        let first = service.known().await;
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
        assert_eq!(first.providers[0].status, ProviderCatalogStatus::Fresh);
        assert_eq!(first.providers[0].models[0].id, ModelId::new("stub-model"));

        // A later check fails; what Shaman knows is then the stale catalog, and
        // reading it asks nothing more of the Provider.
        service.refresh().await;
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);
        let known = service.known().await;
        assert!(matches!(
            known.providers[0].status,
            ProviderCatalogStatus::Stale { .. }
        ));
        assert_eq!(
            runtime.calls.load(Ordering::SeqCst),
            2,
            "a Provider that has answered is never asked again by a reader of what is known"
        );
    }

    /// A remembered catalog says which Models a Provider offered in an earlier
    /// run, not whether it can be used now, so it is asked once all the same.
    #[tokio::test]
    async fn the_known_catalog_asks_a_remembered_provider_once_and_serves_what_it_learned() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::new());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory {
                remembered: vec![remembered("Remembered Stub")],
                remember: None,
            },
        );

        let known = service.known().await;
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
        assert_eq!(known.providers[0].status, ProviderCatalogStatus::Fresh);
        assert_eq!(
            known.providers[0].models[0].display_name, "Stub",
            "what the Provider answered this process replaces what was remembered"
        );

        let again = service.known().await;
        assert_eq!(again.providers[0].models[0].display_name, "Stub");
        assert_eq!(
            runtime.calls.load(Ordering::SeqCst),
            1,
            "a Provider that has answered this process is not asked again"
        );
    }

    #[tokio::test]
    async fn warming_asks_each_provider_once_per_process() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::new());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory {
                remembered: vec![remembered("Remembered Stub")],
                remember: None,
            },
        );
        let mut changes = service.subscribe();

        service.warm();
        assert_eq!(
            service.current().providers[0].status,
            ProviderCatalogStatus::Refreshing
        );
        changes
            .changed()
            .await
            .expect("the catalog announces the settled discovery");
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 1);
        let catalog = service.current();
        assert_eq!(catalog.providers[0].status, ProviderCatalogStatus::Fresh);
        assert_eq!(catalog.providers[0].models[0].display_name, "Stub");

        service.warm();
        tokio::task::yield_now().await;
        assert_eq!(
            runtime.calls.load(Ordering::SeqCst),
            1,
            "a Provider discovered live this process is not asked again on connect"
        );
    }

    #[tokio::test]
    async fn a_provider_whose_discovery_failed_is_not_asked_again_on_connect() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::new());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        service.refresh().await;
        assert_eq!(
            service.refresh().await.providers[0].status,
            ProviderCatalogStatus::Stale {
                message: "temporary catalog outage".to_owned()
            }
        );
        assert_eq!(runtime.calls.load(Ordering::SeqCst), 2);

        service.warm();
        tokio::task::yield_now().await;
        assert_eq!(
            runtime.calls.load(Ordering::SeqCst),
            2,
            "a failure is an answer this process has heard; the user asks again, not every connect"
        );
    }

    /// Everything Shaman logged while `act` ran, as a Log file would carry it.
    async fn log_of(act: impl std::future::Future<Output = ()>) -> String {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("catalog.log");
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_writer(Arc::new(std::fs::File::create(&path).unwrap()))
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        act.await;
        drop(guard);
        std::fs::read_to_string(path).unwrap()
    }

    #[tokio::test]
    async fn a_failed_discovery_is_written_to_the_log_naming_the_provider() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::new());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );

        let log = log_of(async {
            service.refresh().await;
            service.refresh().await;
        })
        .await;

        let warnings: Vec<&str> = log.lines().filter(|line| line.contains("WARN")).collect();
        assert_eq!(
            warnings.len(),
            1,
            "the discovery that failed is worth an operator's attention and the one that \
             succeeded is not, got: {log}"
        );
        assert!(
            warnings[0].contains("provider=stub")
                && warnings[0].contains("temporary catalog outage"),
            "the Log names the Provider and what its discovery failed with, got: {}",
            warnings[0]
        );
    }

    #[tokio::test]
    async fn an_unavailable_provider_is_logged_by_its_reason_and_not_by_what_it_said() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let runtime = Arc::new(FailingAfterFirstRuntime::failing_with(
            ProviderError::unavailable(
                ProviderUnavailability::NotSignedIn,
                "sign in with the Copilot CLI: token ghp_secret was rejected",
                "run `copilot login`",
            ),
        ));
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory::none(),
        );
        service.refresh().await;

        let log = log_of(async {
            service.refresh().await;
        })
        .await;

        let warning = log
            .lines()
            .find(|line| line.contains("WARN"))
            .unwrap_or_else(|| panic!("a Provider found unavailable is logged, got: {log}"));
        assert!(
            warning.contains("provider=stub") && warning.contains("not signed in"),
            "the Log names the Provider and the condition the user fixes outside Shaman, got: {warning}"
        );
        assert!(
            !warning.contains("ghp_secret"),
            "what a Provider says about its credentials is for the user on the Providers tab and \
             never for the Log (ADR-0008), got: {warning}"
        );
    }

    #[tokio::test]
    async fn only_a_successful_discovery_is_remembered() {
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let (remembered_tx, mut remembered_rx) = tokio::sync::mpsc::unbounded_channel();
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![
                Arc::new(FailingAfterFirstRuntime::new()) as Arc<dyn ProviderRuntime>
            ]),
            settings_rx,
            CatalogMemory {
                remembered: Vec::new(),
                remember: Some(Arc::new(move |catalog| {
                    let _ = remembered_tx.send(catalog);
                })),
            },
        );

        service.refresh().await;
        let remembered = remembered_rx
            .recv()
            .await
            .expect("the first discovery succeeds and is remembered");
        assert_eq!(remembered.provider, ProviderId::new("stub"));
        assert_eq!(remembered.models[0].display_name, "Stub");
        assert!(remembered.discovered_at.0 > 0);

        service.refresh().await;
        assert!(
            remembered_rx.try_recv().is_err(),
            "a failed discovery leaves what was remembered alone"
        );
    }

    /// Issue #83: `refresh` must report the settled status of the refresh it waited
    /// for, even when concurrent `list` calls immediately re-arm a new background
    /// refresh between the moment the awaited refresh settles and the moment the
    /// caller reads the status.
    #[tokio::test(flavor = "multi_thread")]
    async fn refresh_reports_the_settled_status_despite_concurrent_list_rearming() {
        let (settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![
                Arc::new(FailingAfterFirstRuntime::new()) as Arc<dyn ProviderRuntime>
            ]),
            settings_rx,
            CatalogMemory::none(),
        );
        assert_eq!(
            service.refresh().await.providers[0].status,
            ProviderCatalogStatus::Fresh
        );

        let stop = Arc::new(AtomicBool::new(false));
        let hammers: Vec<_> = (0..4)
            .map(|_| {
                let service = service.clone();
                let stop = Arc::clone(&stop);
                tokio::spawn(async move {
                    while !stop.load(Ordering::SeqCst) {
                        service.list().await;
                        tokio::task::yield_now().await;
                    }
                })
            })
            .collect();

        for _ in 0..500 {
            let status = &service.refresh().await.providers[0].status;
            assert!(
                matches!(
                    status,
                    ProviderCatalogStatus::Stale { message } if message.contains("temporary catalog outage")
                ),
                "refresh must return the settled status it waited for, got {status:?}"
            );
        }

        stop.store(true, Ordering::SeqCst);
        for hammer in hammers {
            hammer.await.expect("hammer task completes");
        }
        drop(settings);
    }

    const ERRAND_MODEL: &str = "cheap";

    fn choice(id: &str, availability: ModelAvailability) -> ModelOptionChoice {
        ModelOptionChoice {
            id: ModelOptionChoiceId::new(id),
            label: id.to_owned(),
            description: None,
            availability,
        }
    }

    fn select_option(
        id: &str,
        choices: Vec<ModelOptionChoice>,
        default: &str,
    ) -> ModelOptionDescriptor {
        ModelOptionDescriptor {
            id: ModelOptionId::new(id),
            label: id.to_owned(),
            description: None,
            role: ModelOptionRole::Other,
            kind: ModelOptionKind::Select {
                choices,
                default: ModelOptionChoiceId::new(default),
            },
        }
    }

    fn chosen(option: &str, choice: &str) -> ModelOptionSelection {
        ModelOptionSelection {
            id: ModelOptionId::new(option),
            value: ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new(choice),
            },
        }
    }

    /// The Model a Provider might declare its Errands run at: two Options, so a
    /// declaration can name one and leave the other alone.
    fn errand_model(availability: ModelAvailability) -> ModelDescriptor {
        ModelDescriptor {
            provider: ProviderId::new("stub"),
            id: ModelId::new(ERRAND_MODEL),
            display_name: "Errand".to_owned(),
            description: String::new(),
            is_default: false,
            availability,
            options: vec![
                select_option(
                    "effort",
                    vec![
                        choice("thorough", ModelAvailability::Available),
                        choice("brisk", ModelAvailability::Available),
                    ],
                    "thorough",
                ),
                select_option(
                    "verbosity",
                    vec![choice("plain", ModelAvailability::Available)],
                    "plain",
                ),
            ],
            details: Default::default(),
        }
    }

    /// The Model a Provider serves as its default, which is what an Errand runs
    /// at when the declaration cannot be honored.
    fn conversing_model(availability: ModelAvailability) -> ModelDescriptor {
        ModelDescriptor {
            provider: ProviderId::new("stub"),
            id: ModelId::new("conversing"),
            display_name: "Conversing".to_owned(),
            description: String::new(),
            is_default: true,
            availability,
            options: Vec::new(),
            details: Default::default(),
        }
    }

    fn declaration(options: Vec<ModelOptionSelection>) -> AgentSelection {
        AgentSelection {
            provider: ProviderId::new("stub"),
            model: ModelId::new(ERRAND_MODEL),
            options,
        }
    }

    /// A runtime declares the one Option it has something to say about — the
    /// least effort it publishes — and everything else it left unsaid comes
    /// from the Model, so a Provider adding an Option never invalidates a
    /// declaration written before it existed.
    #[test]
    fn a_declaration_is_laid_over_the_declared_models_own_defaults() {
        assert_eq!(
            errand_selection_in(
                &[
                    conversing_model(ModelAvailability::Available),
                    errand_model(ModelAvailability::Available),
                ],
                Some(declaration(vec![chosen("effort", "brisk")])),
            ),
            Some(declaration(vec![
                chosen("effort", "brisk"),
                chosen("verbosity", "plain"),
            ]))
        );
    }

    /// The Selection was declared as a whole and for cheapness, so a Provider
    /// that has withdrawn any part of it has withdrawn the vouching with it,
    /// and the Errand runs at that Provider's default Model instead.
    #[test]
    fn a_declaration_the_catalog_no_longer_carries_gives_way_to_the_default_model() {
        let served = |declared| {
            errand_selection_in(
                &[
                    conversing_model(ModelAvailability::Available),
                    errand_model(ModelAvailability::Available),
                ],
                Some(declared),
            )
        };
        let default =
            Some(conversing_model(ModelAvailability::Available).default_agent_selection());
        assert_eq!(
            served(declaration(vec![chosen("effort", "frugal")])),
            default,
            "an effort the Model no longer offers"
        );
        assert_eq!(
            served(declaration(vec![chosen("cadence", "brisk")])),
            default,
            "an Option the Model does not carry at all"
        );
        assert_eq!(
            errand_selection_in(
                &[conversing_model(ModelAvailability::Available)],
                Some(declaration(Vec::new())),
            ),
            default,
            "a Model that has gone from the catalog"
        );
        assert_eq!(
            errand_selection_in(
                &[
                    conversing_model(ModelAvailability::Available),
                    errand_model(ModelAvailability::Unavailable),
                ],
                Some(declaration(Vec::new())),
            ),
            default,
            "a Model the Provider is serving but cannot run"
        );
    }

    /// Falling back exists so an Errand still gets an answer, so a fallback that
    /// would not answer is no fallback: an Errand is skipped outright rather
    /// than sent to a Model the Provider cannot run or to no Model at all.
    #[test]
    fn a_provider_with_no_default_model_to_fall_back_to_runs_no_errand() {
        assert_eq!(
            errand_selection_in(
                &[conversing_model(ModelAvailability::Unavailable)],
                Some(declaration(Vec::new())),
            ),
            None,
            "a default Model the Provider is serving but cannot run"
        );
        assert_eq!(
            errand_selection_in(&[errand_model(ModelAvailability::Available)], None),
            None,
            "a catalog with no default Model in it at all"
        );
        assert_eq!(errand_selection_in(&[], None), None, "an empty catalog");
    }

    /// A Provider that declares nothing runs its Errands at the Model it
    /// already defaults to, which is what every built-in Provider does until it
    /// has something cheaper to name.
    #[test]
    fn a_provider_declaring_nothing_runs_errands_at_its_default_model() {
        assert_eq!(
            errand_selection_in(
                &[
                    conversing_model(ModelAvailability::Available),
                    errand_model(ModelAvailability::Available),
                ],
                None,
            ),
            Some(conversing_model(ModelAvailability::Available).default_agent_selection())
        );
    }
    fn learnt_select(
        id: &str,
        role: ModelOptionRole,
        choices: &[&str],
        default: &str,
    ) -> ModelOptionDescriptor {
        ModelOptionDescriptor {
            id: ModelOptionId::new(id),
            label: id.to_owned(),
            description: None,
            role,
            kind: ModelOptionKind::Select {
                choices: choices
                    .iter()
                    .map(|choice| ModelOptionChoice {
                        id: ModelOptionChoiceId::new(*choice),
                        label: (*choice).to_owned(),
                        description: None,
                        availability: ModelAvailability::Available,
                    })
                    .collect(),
                default: ModelOptionChoiceId::new(default),
            },
        }
    }

    fn learnt_model(id: &str, options: Vec<ModelOptionDescriptor>) -> ModelDescriptor {
        ModelDescriptor {
            provider: ProviderId::new("stub"),
            id: ModelId::new(id),
            display_name: id.to_owned(),
            description: String::new(),
            is_default: id == "pro",
            availability: ModelAvailability::Available,
            options,
            details: Default::default(),
        }
    }

    fn learnt_ids(models: &[ModelDescriptor]) -> Vec<&str> {
        models.iter().map(|model| model.id.as_str()).collect()
    }

    fn learnt_option_ids(model: &ModelDescriptor) -> Vec<&str> {
        model
            .options
            .iter()
            .map(|option| option.id.as_str())
            .collect()
    }

    #[test]
    fn learning_keeps_what_each_model_was_taught_before_and_takes_the_fully_known_model_whole() {
        let effort = |choices: &[&str], default| {
            learnt_select("effort", ModelOptionRole::ReasoningEffort, choices, default)
        };
        let mode =
            |default| learnt_select("mode", ModelOptionRole::Mode, &["plan", "code"], default);
        let previous = vec![
            learnt_model("pro", vec![effort(&["low", "high"], "high"), mode("plan")]),
            learnt_model("flash", vec![effort(&["low"], "low"), mode("plan")]),
        ];
        let fresh = vec![
            learnt_model("pro", vec![mode("code")]),
            learnt_model("flash", vec![mode("code")]),
            learnt_model("new", vec![mode("code")]),
        ];

        let learned = learn(&previous, fresh, &[ModelId::new("flash")]);

        assert_eq!(learnt_ids(&learned), ["pro", "flash", "new"]);
        assert_eq!(
            learnt_option_ids(&learned[0]),
            ["effort", "mode"],
            "pro keeps the effort it was taught when it last ran"
        );
        assert_eq!(
            learnt_option_ids(&learned[1]),
            ["mode"],
            "flash, run now, offers what it offers now"
        );
        let ModelOptionKind::Select { default, .. } = &learned[1].options[0].kind else {
            panic!("a mode is a select");
        };
        assert_eq!(
            default.as_str(),
            "plan",
            "what one session chose never becomes the default"
        );
        assert_eq!(learnt_option_ids(&learned[2]), ["mode"]);
        crate::provider::validate_models(&learned).expect("the learned catalog is admissible");
    }

    #[test]
    fn learning_drops_a_kept_option_whose_role_a_fresh_one_takes() {
        let previous = vec![learnt_model(
            "pro",
            vec![learnt_select(
                "effort",
                ModelOptionRole::ReasoningEffort,
                &["a"],
                "a",
            )],
        )];
        let fresh = vec![learnt_model(
            "pro",
            vec![learnt_select(
                "budget",
                ModelOptionRole::ReasoningEffort,
                &["b"],
                "b",
            )],
        )];

        let learned = learn(&previous, fresh, &[]);

        assert_eq!(learnt_option_ids(&learned[0]), ["budget"]);
    }

    /// Answers each discovery with the next of `answers`, the last for every one after, and
    /// announces whatever a test teaches it as a Session would.
    struct LearningRuntime {
        answers: Mutex<std::collections::VecDeque<ProviderModelDiscovery>>,
        learned: tokio::sync::broadcast::Sender<ProviderModelDiscovery>,
    }

    impl LearningRuntime {
        fn answering(answers: Vec<ProviderModelDiscovery>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into()),
                learned: tokio::sync::broadcast::channel(8).0,
            })
        }
    }

    impl ProviderRuntime for LearningRuntime {
        fn provider_id(&self) -> ProviderId {
            ProviderId::new("stub")
        }

        fn display_name(&self) -> &str {
            "Stub"
        }

        fn source(&self) -> ProviderSource {
            ProviderSource::Manual
        }

        fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
            let mut answers = self.answers.lock().unwrap();
            let answer = if answers.len() > 1 {
                answers.pop_front()
            } else {
                answers.front().cloned()
            }
            .expect("an answer");
            Box::pin(async move { Ok(answer) })
        }

        fn subscribe_learned_models(
            &self,
        ) -> Option<tokio::sync::broadcast::Receiver<ProviderModelDiscovery>> {
            Some(self.learned.subscribe())
        }

        fn start_session(
            &self,
            _request: ProviderSessionRequest,
        ) -> ProviderFuture<'_, ProviderSessionConnection> {
            unimplemented!("catalog tests never start Sessions")
        }

        fn run_errand(
            &self,
            _errand: crate::provider::ProviderErrand,
        ) -> crate::provider::ErrandFuture<'_> {
            unimplemented!("catalog tests never run Errands")
        }

        fn errand_selection(&self) -> Option<AgentSelection> {
            None
        }

        fn shutdown(&self) -> ProviderFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    fn effort(default: &str) -> ModelOptionDescriptor {
        learnt_select(
            "effort",
            ModelOptionRole::ReasoningEffort,
            &["low", "high"],
            default,
        )
    }

    fn mode() -> ModelOptionDescriptor {
        learnt_select("mode", ModelOptionRole::Mode, &["plan", "code"], "plan")
    }

    fn stand_in() -> ProviderModelDiscovery {
        ProviderModelDiscovery::new(vec![learnt_model("default", Vec::new())]).standing_in()
    }

    type Remembered = Arc<Mutex<Vec<RememberedProviderCatalog>>>;

    fn learning_service(
        runtime: &Arc<LearningRuntime>,
        remembered: Vec<RememberedProviderCatalog>,
    ) -> (ModelCatalogService, Remembered) {
        let written: Remembered = Arc::default();
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![runtime.clone() as Arc<dyn ProviderRuntime>]),
            settings_rx,
            CatalogMemory {
                remembered,
                remember: Some({
                    let written = written.clone();
                    Arc::new(move |catalog| written.lock().unwrap().push(catalog))
                }),
            },
        );
        (service, written)
    }

    fn remembering(models: Vec<ModelDescriptor>) -> RememberedProviderCatalog {
        RememberedProviderCatalog {
            provider: ProviderId::new("stub"),
            models,
            warning: None,
            discovered_at: SessionTimestamp(1),
        }
    }

    /// A Provider that names no Model for a moment, as agy may while it starts, costs nothing it
    /// named before: its stand-in serves only where nothing real is held, and is never
    /// remembered.
    #[tokio::test]
    async fn a_stand_in_never_replaces_real_models_and_is_never_remembered() {
        let runtime = LearningRuntime::answering(vec![stand_in()]);
        let (service, written) = learning_service(
            &runtime,
            vec![remembering(vec![learnt_model("pro", vec![effort("low")])])],
        );

        let catalog = service.refresh().await;

        assert_eq!(learnt_ids(&catalog.providers[0].models), ["pro"]);
        assert_eq!(catalog.providers[0].status, ProviderCatalogStatus::Fresh);
        assert!(
            written.lock().unwrap().is_empty(),
            "a stand-in is never remembered"
        );

        let runtime = LearningRuntime::answering(vec![stand_in()]);
        let (service, written) = learning_service(&runtime, Vec::new());
        let catalog = service.refresh().await;
        assert_eq!(
            learnt_ids(&catalog.providers[0].models),
            ["default"],
            "with nothing real held, the stand-in serves"
        );
        assert!(written.lock().unwrap().is_empty());
    }

    /// A stand-in served gives way to the first real Models the Provider names.
    #[tokio::test]
    async fn real_models_replace_a_stand_in() {
        let runtime = LearningRuntime::answering(vec![
            stand_in(),
            ProviderModelDiscovery::new(vec![learnt_model("pro", Vec::new())]),
        ]);
        let (service, _) = learning_service(&runtime, Vec::new());
        service.refresh().await;

        let catalog = service.refresh().await;

        assert_eq!(learnt_ids(&catalog.providers[0].models), ["pro"]);
    }

    /// A Provider learning its Models' options one at a time keeps what each was taught before,
    /// across restarts.
    #[tokio::test]
    async fn a_lazy_discovery_keeps_what_each_model_was_taught_before() {
        let runtime = LearningRuntime::answering(vec![
            ProviderModelDiscovery::new(vec![
                learnt_model("pro", vec![mode()]),
                learnt_model("flash", vec![effort("low"), mode()]),
            ])
            .knowing_fully(vec![ModelId::new("flash")]),
        ]);
        let (service, written) = learning_service(
            &runtime,
            vec![remembering(vec![learnt_model(
                "pro",
                vec![effort("high"), mode()],
            )])],
        );

        let catalog = service.refresh().await;

        let models = &catalog.providers[0].models;
        assert_eq!(learnt_option_ids(&models[0]), ["effort", "mode"]);
        assert_eq!(learnt_option_ids(&models[1]), ["effort", "mode"]);
        assert_eq!(
            written
                .lock()
                .unwrap()
                .last()
                .map(|remembered| remembered.models.clone()),
            Some(models.clone()),
            "what was learned is remembered"
        );
    }

    /// What a Session learns of its Models reaches the catalog, and is remembered, without the
    /// Provider being asked anything.
    #[tokio::test]
    async fn models_a_session_learns_are_taken_in_and_remembered() {
        let runtime = LearningRuntime::answering(vec![
            ProviderModelDiscovery::new(vec![
                learnt_model("pro", vec![mode()]),
                learnt_model("flash", vec![mode()]),
            ])
            .knowing_fully(vec![ModelId::new("pro")]),
        ]);
        let (service, written) = learning_service(&runtime, Vec::new());
        service.refresh().await;
        let mut changes = service.subscribe();
        changes.borrow_and_update();

        runtime
            .learned
            .send(
                ProviderModelDiscovery::new(vec![
                    learnt_model("pro", vec![mode()]),
                    learnt_model("flash", vec![effort("high"), mode()]),
                ])
                .knowing_fully(vec![ModelId::new("flash")]),
            )
            .expect("the catalog follows what is learned");
        tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
            .await
            .expect("the catalog takes it in")
            .expect("the catalog lives on");

        let models = service.current().providers[0].models.clone();
        assert_eq!(learnt_option_ids(&models[1]), ["effort", "mode"]);
        assert_eq!(
            written
                .lock()
                .unwrap()
                .last()
                .map(|remembered| remembered.models.clone()),
            Some(models)
        );
    }

    fn defaulting(mut models: Vec<ModelDescriptor>, default: Option<&str>) -> Vec<ModelDescriptor> {
        for model in &mut models {
            model.is_default = Some(model.id.as_str()) == default;
        }
        models
    }

    fn default_of(models: &[ModelDescriptor]) -> Vec<&str> {
        models
            .iter()
            .filter(|model| model.is_default)
            .map(|model| model.id.as_str())
            .collect()
    }

    /// The Provider's default is the probe's to say: a Session running another Model teaches
    /// its options, never that it is the default, here or in what is remembered.
    #[tokio::test]
    async fn what_a_session_teaches_never_moves_the_default() {
        let runtime = LearningRuntime::answering(vec![
            ProviderModelDiscovery::new(defaulting(
                vec![
                    learnt_model("pro", vec![mode()]),
                    learnt_model("flash", vec![mode()]),
                ],
                Some("flash"),
            ))
            .knowing_fully(vec![ModelId::new("flash")]),
        ]);
        let (service, written) = learning_service(&runtime, Vec::new());
        service.refresh().await;
        let mut changes = service.subscribe();
        changes.borrow_and_update();

        runtime
            .learned
            .send(
                ProviderModelDiscovery::new(defaulting(
                    vec![
                        learnt_model("pro", vec![effort("high"), mode()]),
                        learnt_model("flash", vec![mode()]),
                    ],
                    None,
                ))
                .knowing_fully(vec![ModelId::new("pro")]),
            )
            .expect("the catalog follows what is learned");
        tokio::time::timeout(std::time::Duration::from_secs(5), changes.changed())
            .await
            .expect("the catalog takes it in")
            .expect("the catalog lives on");

        let models = service.current().providers[0].models.clone();
        assert_eq!(learnt_option_ids(&models[0]), ["effort", "mode"]);
        assert_eq!(default_of(&models), ["flash"], "the probe's default stands");
        let remembered = written.lock().unwrap().last().cloned().expect("remembered");
        assert_eq!(default_of(&remembered.models), ["flash"]);
    }

    /// Learning keeps the default the catalog held where the answer names none, and takes a
    /// discovery's own where it names one.
    #[test]
    fn learning_keeps_the_default_held_where_the_answer_names_none() {
        let previous = defaulting(
            vec![
                learnt_model("pro", Vec::new()),
                learnt_model("flash", Vec::new()),
            ],
            Some("flash"),
        );
        let fresh = defaulting(
            vec![
                learnt_model("pro", Vec::new()),
                learnt_model("flash", Vec::new()),
            ],
            None,
        );

        assert_eq!(default_of(&learn(&previous, fresh.clone(), &[])), ["flash"]);
        let probed = defaulting(fresh, Some("pro"));
        assert_eq!(
            default_of(&learn(&previous, probed, &[])),
            ["pro"],
            "a discovery naming a default is taken at its word"
        );
    }

    /// An ACP Provider's runtime as the catalog sees it: asking it what it offers would launch
    /// it, so its catalog waits for a reader; it counts each time it is asked.
    struct ReadLazily {
        provider: crate::provider::AcpProvider,
        asked: Arc<AtomicUsize>,
    }

    impl ProviderRuntime for ReadLazily {
        fn provider_id(&self) -> ProviderId {
            self.provider.id().clone()
        }

        fn display_name(&self) -> &str {
            self.provider.display_name()
        }

        fn kind(&self) -> crate::protocol::ProviderKind {
            crate::protocol::ProviderKind::Acp
        }

        fn source(&self) -> ProviderSource {
            self.provider.source()
        }

        fn discovers_when_read(&self) -> bool {
            true
        }

        fn list_models(&self) -> ProviderFuture<'_, ProviderModelDiscovery> {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let model = ModelDescriptor {
                provider: self.provider_id(),
                ..learnt_model("pro", Vec::new())
            };
            Box::pin(async move { Ok(ProviderModelDiscovery::new(vec![model])) })
        }

        fn start_session(
            &self,
            _request: ProviderSessionRequest,
        ) -> ProviderFuture<'_, ProviderSessionConnection> {
            unimplemented!("catalog tests never start Sessions")
        }

        fn run_errand(
            &self,
            _errand: crate::provider::ProviderErrand,
        ) -> crate::provider::ErrandFuture<'_> {
            unimplemented!("catalog tests never run Errands")
        }

        fn errand_selection(&self) -> Option<AgentSelection> {
            None
        }

        fn shutdown(&self) -> ProviderFuture<'_, ()> {
            Box::pin(async { Ok(()) })
        }
    }

    /// An ACP Provider coming to be hosted and on — found on this machine as a Server starts,
    /// say — is not launched to ask what it offers until a client reads the catalog.
    #[tokio::test]
    async fn an_acp_provider_newly_hosted_is_asked_what_it_offers_only_as_a_client_reads() {
        let asked = Arc::new(AtomicUsize::new(0));
        let registry = ProviderRegistry::launching_acp_with(Vec::new(), {
            let asked = asked.clone();
            Arc::new(move |provider| {
                Arc::new(ReadLazily {
                    provider,
                    asked: asked.clone(),
                })
            })
        });
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let service =
            ModelCatalogService::new(registry.clone(), settings_rx, CatalogMemory::none());
        let mut changes = service.subscribe();
        let provider = ProviderId::new("lazy");

        registry.offer(crate::provider::AcpProvider::new(
            provider.clone(),
            ProviderSource::Registry,
            "Lazy",
            "lazy-acp",
        ));
        tokio::time::timeout(std::time::Duration::from_secs(10), changes.changed())
            .await
            .expect("the catalog follows the registry in time")
            .expect("the catalog follows the registry");

        let waiting = service
            .lock()
            .catalogs
            .iter()
            .find(|catalog| catalog.provider == provider)
            .expect("the Provider newly hosted has a catalog")
            .clone();
        assert!(waiting.is_enabled(), "a Provider installed is on");
        assert!(
            !waiting.state.lock().unwrap().refreshing,
            "no discovery begins as the Provider comes to be hosted"
        );
        assert_eq!(asked.load(Ordering::SeqCst), 0);

        let read = service.current();
        assert_eq!(
            read.providers
                .iter()
                .find(|catalog| catalog.provider == provider)
                .map(|catalog| &catalog.status),
            Some(&ProviderCatalogStatus::Refreshing),
            "a client reading the catalog begins its discovery"
        );
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while asked.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the Provider is asked in time");
        service.current();
        assert_eq!(
            asked.load(Ordering::SeqCst),
            1,
            "reading again asks nothing more"
        );
    }

    /// An ACP Provider hosted from the start, and the Server warming the catalog on its own —
    /// to wake for a scheduled Compaction, say — launch nothing: only a client reading does.
    /// A Native Provider the Server warms is asked as before.
    #[tokio::test]
    async fn the_server_warming_on_its_own_asks_no_acp_provider() {
        let asked = Arc::new(AtomicUsize::new(0));
        let lazy: Arc<dyn ProviderRuntime> = Arc::new(ReadLazily {
            provider: crate::provider::AcpProvider::new(
                ProviderId::new("lazy"),
                ProviderSource::Manual,
                "Lazy",
                "lazy-acp",
            ),
            asked: asked.clone(),
        });
        let native = Arc::new(FailingAfterFirstRuntime::new());
        let (_settings, settings_rx) = watch::channel(SettingsSnapshot::default());
        let service = ModelCatalogService::new(
            ProviderRegistry::new(vec![native.clone() as Arc<dyn ProviderRuntime>, lazy]),
            settings_rx,
            CatalogMemory::none(),
        );

        service.warm_unread();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while native.calls.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the Native Provider is asked in time");
        assert_eq!(
            asked.load(Ordering::SeqCst),
            0,
            "the ACP Provider is never launched for the Server alone"
        );

        service.warm();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while asked.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a client's read asks the ACP Provider in time");
    }
}
