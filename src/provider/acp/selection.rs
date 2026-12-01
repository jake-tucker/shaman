//! What one session runs under: the Model and Model Options a Turn's Selection asks for, applied
//! to the Provider's session, and what the session teaches the Model Catalog as it goes
//! (ADR 0093).
//!
//! A Turn's Selection is applied as the Turn begins, Model first: the session's options may
//! change with its Model, so the rest are applied against what the Provider says after it. An
//! option already at its value, or one the session no longer offers, is passed over. A fresh
//! process starts at the Provider's own defaults, so applying each Turn's Selection against what
//! the session says now carries a Selection into a process resumed after a restart.
//!
//! A Model is applied only where the session offers it. One Shaman offers in place of any the
//! Provider names ([`ProviderModelDiscovery::stand_in`]) is offered by no session, so no request
//! is made for it, whatever it is called, while a Model of the Provider's own is applied whatever
//! it is called.
//!
//! Whatever the session says of its Models and options — as it opens, as an option is set, or in
//! a `config_option_update` or `current_mode_update` — is taught to the Model Catalog: every
//! option of the Model it runs now, and the session's own options for every other. It is kept,
//! too, in the runtime's memory of the Shaman Session ([`SessionMemory`]), for a later process
//! of the session whose Provider says nothing of it as it resumes.

use std::sync::{Arc, Mutex as StdMutex};

use serde_json::{Value, json};
use tokio::{sync::broadcast, time::Duration};

use super::{
    catalog::{Effective, ModelSetter, OptionSetter, Surface},
    memory::SessionMemory,
    transport::AcpTransport,
    wire::{
        SessionNotification, SessionUpdate, SetConfigOptionParams, SetConfigOptionResponse,
        SetModeParams, SetModelParams,
    },
};
use crate::{
    protocol::{
        AgentSelection, ModelDescriptor, ModelId, ModelOptionRole, ModelOptionSelection,
        ModelOptionValue, ProviderId, SessionId,
    },
    provider::ProviderModelDiscovery,
};

/// What one session runs under, as far as its Provider has said, and where what it learns is
/// taught.
pub(super) struct SelectionApplier {
    provider: ProviderId,
    name: Arc<str>,
    acp_session_id: String,
    surface: StdMutex<Surface>,
    learned: broadcast::Sender<ProviderModelDiscovery>,
    /// What was last taught, so the same is not taught again each Turn.
    taught: StdMutex<Option<Vec<ModelDescriptor>>>,
    /// Where the surface is kept for the Shaman Session, where the session is one's.
    memory: SessionMemory,
    session_id: Option<SessionId>,
}

/// Who a session's selection belongs to and where what it learns goes.
pub(super) struct Belonging {
    pub(super) provider: ProviderId,
    pub(super) name: Arc<str>,
    pub(super) acp_session_id: String,
    pub(super) session_id: Option<SessionId>,
    pub(super) memory: SessionMemory,
    pub(super) learned: broadcast::Sender<ProviderModelDiscovery>,
}

impl SelectionApplier {
    /// The selection of a session whose setup said `surface`. Where it said nothing of its Models
    /// and options, as a Provider resuming a session may not, what an earlier process of the
    /// same Shaman Session said stands in for it, every value unknown ([`Surface::recalled`]).
    pub(super) fn new(belonging: Belonging, surface: Surface) -> Arc<Self> {
        let Belonging {
            provider,
            name,
            acp_session_id,
            session_id,
            memory,
            learned,
        } = belonging;
        let surface = match session_id {
            Some(session_id) if !surface.says_anything() => memory
                .surface(session_id)
                .map_or(surface, Surface::recalled),
            _ => surface,
        };
        let applier = Arc::new(Self {
            provider,
            name,
            acp_session_id,
            surface: StdMutex::new(surface),
            learned,
            taught: StdMutex::new(None),
            memory,
            session_id,
        });
        applier.changed();
        applier
    }

    fn surface(&self) -> std::sync::MutexGuard<'_, Surface> {
        self.surface
            .lock()
            .expect("ACP selection lock is not poisoned")
    }

    /// Takes in a config or mode update the Provider sent of its session, and teaches what it
    /// says.
    pub(super) fn observe(&self, notification: &SessionNotification) {
        if notification.session_id != self.acp_session_id
            || !notification.update.changes_selection()
        {
            return;
        }
        {
            let mut surface = self.surface();
            match &notification.update {
                SessionUpdate::ConfigOptionUpdate(update) => {
                    surface.replace_config_options(update.config_options.clone());
                }
                SessionUpdate::CurrentModeUpdate(update) => {
                    surface.set_current_mode(&update.current_mode_id);
                }
                _ => {}
            }
        }
        self.changed();
    }

    /// The Model the session runs now, where it names one.
    pub(super) fn current_model(&self) -> Option<ModelId> {
        self.surface().current_model().map(ModelId::new)
    }

    /// What the session runs under of what `requested` asks.
    pub(super) fn effective(&self, requested: &AgentSelection) -> Effective {
        self.surface().effective(requested)
    }

    /// What the session says changed: it is kept for the Shaman Session, and taught.
    fn changed(&self) {
        let surface = self.surface().clone();
        if let Some(session_id) = self.session_id
            && surface.says_anything()
        {
            self.memory.keep_surface(session_id, &surface);
        }
        self.teach(&surface);
    }

    /// Teaches the Model Catalog what the session says of its Models now, where it names any,
    /// says which it runs, and says something it has not already taught.
    fn teach(&self, surface: &Surface) {
        // A session that cannot say which Model it runs cannot say whose options are whose.
        if surface.current_model().is_none() && !surface.models().is_empty() {
            return;
        }
        let models = surface.catalog(&self.provider);
        let fully_known = surface.fully_known_model();
        if models.is_empty() {
            return;
        }
        {
            let mut taught = self
                .taught
                .lock()
                .expect("ACP selection lock is not poisoned");
            if taught.as_ref() == Some(&models) {
                return;
            }
            *taught = Some(models.clone());
        }
        // Nothing need hear it: a runtime outside a Server teaches no catalog.
        let _ = self.learned.send(
            ProviderModelDiscovery::new(models).knowing_fully(fully_known.into_iter().collect()),
        );
    }

    /// Applies `selection` to the session: its Model first, where the session offers it and runs
    /// another, then each option it names that the session still offers at another value. A
    /// Provider refusing one is logged and the rest applied, the Turn running under whatever the
    /// session then runs. Teaches what the session says afterwards.
    pub(super) async fn apply(
        &self,
        transport: &AcpTransport,
        selection: &AgentSelection,
        bound: Duration,
    ) {
        self.apply_model(transport, &selection.model, bound).await;
        for option in &selection.options {
            self.apply_option(transport, option, bound).await;
        }
        self.changed();
    }

    /// Applies `selection` as [`Self::apply`] does, but for any option choosing the session's
    /// mode, which stays the Provider's own: an Errand's session runs as Shaman runs every
    /// Errand, whatever mode a Selection would choose for a user's Turn (ADR 0093).
    pub(super) async fn apply_without_mode(
        &self,
        transport: &AcpTransport,
        selection: &AgentSelection,
        bound: Duration,
    ) {
        self.apply_model(transport, &selection.model, bound).await;
        let modes = self
            .surface()
            .options()
            .into_iter()
            .filter(|offered| offered.descriptor.role == ModelOptionRole::Mode)
            .map(|offered| offered.descriptor.id)
            .collect::<Vec<_>>();
        for option in &selection.options {
            if !modes.contains(&option.id) {
                self.apply_option(transport, option, bound).await;
            }
        }
        self.changed();
    }

    async fn apply_model(&self, transport: &AcpTransport, model: &ModelId, bound: Duration) {
        let model = model.as_str();
        let setter = {
            let surface = self.surface();
            if surface.current_model().as_deref() == Some(model) || !surface.offers_model(model) {
                return;
            }
            surface.model_setter()
        };
        match setter {
            Some(ModelSetter::Config { config_id }) => {
                self.set_config_option(transport, &config_id, None, json!(model), bound)
                    .await;
            }
            Some(ModelSetter::Legacy) => {
                let set = transport
                    .request(
                        "session/set_model",
                        &SetModelParams {
                            session_id: &self.acp_session_id,
                            model_id: model,
                        },
                        Some(bound),
                    )
                    .await;
                match set {
                    Ok(_) => self.surface().set_current_legacy_model(model),
                    Err(failure) => self.refused("its model", &failure),
                }
            }
            None => {}
        }
    }

    async fn apply_option(
        &self,
        transport: &AcpTransport,
        option: &ModelOptionSelection,
        bound: Duration,
    ) {
        let offered = self
            .surface()
            .options()
            .into_iter()
            .find(|offered| offered.descriptor.id == option.id);
        let Some(offered) = offered else {
            return;
        };
        if offered.current == option.value {
            return;
        }
        match (offered.setter, &option.value) {
            (
                OptionSetter::Config {
                    config_id,
                    boolean: false,
                },
                ModelOptionValue::Select { choice },
            ) => {
                self.set_config_option(transport, &config_id, None, json!(choice.as_str()), bound)
                    .await;
            }
            (
                OptionSetter::Config {
                    config_id,
                    boolean: true,
                },
                ModelOptionValue::Toggle { enabled },
            ) => {
                self.set_config_option(
                    transport,
                    &config_id,
                    Some("boolean"),
                    json!(enabled),
                    bound,
                )
                .await;
            }
            (OptionSetter::LegacyMode, ModelOptionValue::Select { choice }) => {
                let set = transport
                    .request(
                        "session/set_mode",
                        &SetModeParams {
                            session_id: &self.acp_session_id,
                            mode_id: choice.as_str(),
                        },
                        Some(bound),
                    )
                    .await;
                match set {
                    Ok(_) => self.surface().set_current_mode(choice.as_str()),
                    Err(failure) => self.refused("its mode", &failure),
                }
            }
            // A value of another kind than the option takes was never offered.
            _ => {}
        }
    }

    async fn set_config_option(
        &self,
        transport: &AcpTransport,
        config_id: &str,
        kind: Option<&'static str>,
        value: Value,
        bound: Duration,
    ) {
        let set = transport
            .request(
                "session/set_config_option",
                &SetConfigOptionParams {
                    session_id: &self.acp_session_id,
                    config_id,
                    kind,
                    value: value.clone(),
                },
                Some(bound),
            )
            .await;
        match set {
            Ok(answer) => {
                let answer: SetConfigOptionResponse =
                    serde_json::from_value(answer).unwrap_or_default();
                let mut surface = self.surface();
                match answer.config_options {
                    Some(options) => surface.replace_config_options(options),
                    // A Provider answering with nothing is taken to have set what it was asked.
                    None => surface.set_config_value(config_id, value),
                }
            }
            Err(failure) => self.refused(config_id, &failure),
        }
    }

    fn refused(&self, what: &str, failure: &super::transport::RpcFailure) {
        tracing::warn!(
            provider = %self.name,
            "ACP Provider did not set {what} as the turn's selection asked: {failure}"
        );
    }
}
