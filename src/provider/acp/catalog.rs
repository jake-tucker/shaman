//! What an ACP Provider says of its Models and their options, mapped onto Shaman's Model Catalog
//! (ADR 0093).
//!
//! A Provider says it in a session's setup, and again as the session goes: in the `configOptions`
//! of `session/new`, `session/load` and `session/resume`, in the answer to each
//! `session/set_config_option`, and in every `config_option_update`; or, where it predates config
//! options, in the legacy `models` and `modes` and the `current_mode_update`s that follow. A
//! [`Surface`] holds the latest of it for one session, and reads it two ways: as the catalog it
//! teaches ([`Surface::catalog`]), and as how a Selection is applied to the session
//! ([`Surface::model_setter`], [`Surface::options`]).
//!
//! - **Models.** A `select` config option of category `model` lists them, its groups flattened in
//!   order; only where there is none do the legacy `models` list them.
//! - **Options.** Every other `select` or `boolean` config option is a Model Option: category
//!   `thought_level` a Reasoning Effort, `speed` a Speed, `mode` a Mode, and anything else, or a
//!   second option of a role already taken, an Other. A second `mode` is dropped rather than made
//!   an Other, since an Other is an Agent's to choose and a `mode` never is. The legacy `modes`
//!   stand for a Mode only where no config option is one.
//! - **Scope.** `thought_level`, `speed` and `model_config` belong to the Model they were read
//!   under, and are taught as the current Model's alone; every other option belongs to the session
//!   and is taught as every Model's, so a `mode` stays choosable whatever Model is chosen.
//! - **IDs.** A config option keeps its own ID as its Model Option's, but for one spelled
//!   `routing_tier`, which every Provider's Routing Tier goes by and no ACP option ever is, or one
//!   that could be mistaken for such an escape: those take [`ESCAPE`] ahead of them, and each is
//!   set at the Provider by its own ID, which its [`OptionSetter`] keeps.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::wire::{
    ConfigOptionKind, ConfigSelectEntry, SessionConfigOption, SessionModeState, SessionModelState,
    SessionSetupResponse,
};
use crate::protocol::{
    AgentSelection, ModelAvailability, ModelDescriptor, ModelDetails, ModelId, ModelOptionChoice,
    ModelOptionChoiceId, ModelOptionDescriptor, ModelOptionId, ModelOptionKind, ModelOptionRole,
    ModelOptionSelection, ModelOptionValue, ProviderId, ROUTING_TIER_OPTION_ID,
};

/// What a config option ID that would collide with one of Shaman's own takes ahead of it.
pub(super) const ESCAPE: &str = "acp:";

/// The Model Option ID the legacy `modes` go by.
pub(super) const LEGACY_MODE_ID: &str = "mode";

const MODEL: &str = "model";
const THOUGHT_LEVEL: &str = "thought_level";
const SPEED: &str = "speed";
const MODE: &str = "mode";
const MODEL_CONFIG: &str = "model_config";

/// The Model Option ID a config option goes by.
pub(super) fn option_id(config_id: &str) -> ModelOptionId {
    if config_id == ROUTING_TIER_OPTION_ID || config_id.starts_with(ESCAPE) {
        ModelOptionId::new(format!("{ESCAPE}{config_id}"))
    } else {
        ModelOptionId::new(config_id)
    }
}

/// One Model a session offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct OfferedModel {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) description: Option<String>,
}

/// How a Model is chosen in a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum ModelSetter {
    /// By `session/set_config_option` on the config option of category `model`.
    Config { config_id: String },
    /// By the legacy `session/set_model`.
    Legacy,
}

/// How a Model Option is set in a session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum OptionSetter {
    /// By `session/set_config_option`, saying `type: "boolean"` where it is one.
    Config { config_id: String, boolean: bool },
    /// By the legacy `session/set_mode`.
    LegacyMode,
}

/// One Model Option a session offers, with how it is set and what it is set to now.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MappedOption {
    pub(super) descriptor: ModelOptionDescriptor,
    /// Whether it belongs to the Model it was read under rather than to the session.
    pub(super) model_scoped: bool,
    pub(super) setter: OptionSetter,
    /// Its value now, or [`ModelOptionValue::Unknown`] where the session has not said.
    pub(super) current: ModelOptionValue,
}

/// What a session runs under, read against what a Turn asked of it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Effective {
    /// What the session runs under, as far as it says: what was asked, where it does not.
    pub(super) selection: AgentSelection,
    /// What was asked that the session does not say it runs: `the model`, or an option's label.
    pub(super) unconfirmed: Vec<String>,
}

/// The latest a session has said of its Models and their options.
///
/// It is written as the setup answering `session/new` is, so a session's Resume State can carry
/// it ([`Self::recalled`]) into a process started after the Server restarts.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Surface {
    /// Its config options, where it sends any; `None` where it never has.
    #[serde(skip_serializing_if = "Option::is_none")]
    config_options: Option<Vec<SessionConfigOption>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<SessionModelState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    modes: Option<SessionModeState>,
}

impl Surface {
    /// Whether the Provider has said anything at all of its Models and options.
    pub(super) fn says_anything(&self) -> bool {
        self.config_options.is_some() || self.models.is_some() || self.modes.is_some()
    }

    /// What an earlier process of the same session said, carried into a process whose Provider
    /// says nothing of it: which Models and options there are, which a Provider keeps with its
    /// session, but not what each is set to, which a fresh process may have reset. Every value
    /// is then unknown until the Provider says it, so a Turn's Selection is applied whole.
    pub(super) fn recalled(mut self) -> Self {
        for option in self.config_options.iter_mut().flatten() {
            option.current_value = Value::Null;
        }
        if let Some(models) = &mut self.models {
            models.current_model_id.clear();
        }
        if let Some(modes) = &mut self.modes {
            modes.current_mode_id.clear();
        }
        self
    }

    /// What a session's setup said.
    pub(super) fn from_setup(setup: &SessionSetupResponse) -> Self {
        Self {
            config_options: setup.config_options.clone(),
            models: setup.models.clone(),
            modes: setup.modes.clone(),
        }
    }

    /// The Provider sent its config options whole again, as an answer to
    /// `session/set_config_option` or a `config_option_update` does.
    pub(super) fn replace_config_options(&mut self, options: Vec<SessionConfigOption>) {
        self.config_options = Some(options);
    }

    /// The session's mode is now `mode_id`: its legacy mode, and the config option of category
    /// `mode` where it has one.
    pub(super) fn set_current_mode(&mut self, mode_id: &str) {
        if let Some(modes) = &mut self.modes {
            modes.current_mode_id = mode_id.to_owned();
        }
        if let Some(option) = self
            .config_options
            .iter_mut()
            .flatten()
            .find(|option| is_category(option, MODE))
        {
            option.current_value = Value::String(mode_id.to_owned());
        }
    }

    /// The config option `config_id` is now at `value`.
    pub(super) fn set_config_value(&mut self, config_id: &str, value: Value) {
        if let Some(option) = self
            .config_options
            .iter_mut()
            .flatten()
            .find(|option| option.id == config_id)
        {
            option.current_value = value;
        }
    }

    /// The legacy model is now `model_id`.
    pub(super) fn set_current_legacy_model(&mut self, model_id: &str) {
        if let Some(models) = &mut self.models {
            models.current_model_id = model_id.to_owned();
        }
    }

    fn config_options(&self) -> &[SessionConfigOption] {
        self.config_options.as_deref().unwrap_or_default()
    }

    /// The `select` config option of category `model`, where there is one.
    fn model_option(&self) -> Option<&SessionConfigOption> {
        self.config_options()
            .iter()
            .find(|option| is_category(option, MODEL) && option.kind == ConfigOptionKind::Select)
    }

    /// Every Model the session offers, in the order the Provider lists them.
    pub(super) fn models(&self) -> Vec<OfferedModel> {
        let models = match self.model_option() {
            Some(option) => choices(option)
                .into_iter()
                .map(|choice| OfferedModel {
                    id: choice.value,
                    name: choice.name,
                    description: choice.description,
                })
                .collect(),
            None => self
                .models
                .iter()
                .flat_map(|models| &models.available_models)
                .map(|model| OfferedModel {
                    id: model.model_id.clone(),
                    name: model.name.clone(),
                    description: model.description.clone(),
                })
                .collect::<Vec<_>>(),
        };
        once_each(models, |model| model.id.trim())
    }

    /// The Model the session runs now, where it names one it offers.
    pub(super) fn current_model(&self) -> Option<String> {
        let current = match self.model_option() {
            Some(option) => option.current_value.as_str().map(str::to_owned),
            None => self
                .models
                .as_ref()
                .map(|models| models.current_model_id.clone()),
        }?;
        self.models()
            .iter()
            .any(|model| model.id == current)
            .then_some(current)
    }

    /// The Model the session runs now, or where it names none, the first it offers: the one a
    /// catalog made of [`Self::catalog`] knows every option of.
    fn running_or_first(&self) -> Option<String> {
        self.current_model()
            .or_else(|| self.models().into_iter().next().map(|model| model.id))
    }

    /// Whether the session offers the Model `model`.
    pub(super) fn offers_model(&self, model: &str) -> bool {
        self.models().iter().any(|offered| offered.id == model)
    }

    /// How a Model is chosen in the session, where one can be.
    pub(super) fn model_setter(&self) -> Option<ModelSetter> {
        match self.model_option() {
            Some(option) => Some(ModelSetter::Config {
                config_id: option.id.clone(),
            }),
            None => self.models.as_ref().map(|_| ModelSetter::Legacy),
        }
    }

    /// Every Model Option the session offers, in the order the Provider lists them.
    pub(super) fn options(&self) -> Vec<MappedOption> {
        let mut mapped: Vec<MappedOption> = Vec::new();
        for option in self.config_options() {
            if is_category(option, MODEL) && option.kind == ConfigOptionKind::Select {
                continue;
            }
            let Some((kind, current)) = option_kind(option) else {
                continue;
            };
            let category = option.category.as_deref().unwrap_or_default();
            let mut role = match category {
                THOUGHT_LEVEL => ModelOptionRole::ReasoningEffort,
                SPEED => ModelOptionRole::Speed,
                MODE => ModelOptionRole::Mode,
                _ => ModelOptionRole::Other,
            };
            if role != ModelOptionRole::Other
                && mapped.iter().any(|taken| taken.descriptor.role == role)
            {
                // A second `mode` is dropped rather than made an Other, as a second option of
                // any other taken role is: an Other is an Agent's to choose, and a `mode` may
                // relax what the Provider asks permission for, which only the user chooses
                // (ADR 0093).
                if role == ModelOptionRole::Mode {
                    continue;
                }
                role = ModelOptionRole::Other;
            }
            let id = option_id(&option.id);
            if mapped.iter().any(|taken| taken.descriptor.id == id) {
                continue;
            }
            mapped.push(MappedOption {
                descriptor: ModelOptionDescriptor {
                    id,
                    label: label(&option.name, &option.id),
                    description: option.description.clone().filter(|text| !text.is_empty()),
                    role,
                    kind,
                },
                model_scoped: matches!(category, THOUGHT_LEVEL | SPEED | MODEL_CONFIG),
                setter: OptionSetter::Config {
                    config_id: option.id.clone(),
                    boolean: option.kind == ConfigOptionKind::Boolean,
                },
                current,
            });
        }
        if let Some(mode) = self.legacy_mode(&mapped) {
            mapped.push(mode);
        }
        mapped
    }

    /// The legacy `modes` as a Mode, where no config option is one and none takes its ID.
    fn legacy_mode(&self, mapped: &[MappedOption]) -> Option<MappedOption> {
        let modes = self.modes.as_ref()?;
        let id = ModelOptionId::new(LEGACY_MODE_ID);
        if mapped.iter().any(|taken| {
            taken.descriptor.role == ModelOptionRole::Mode || taken.descriptor.id == id
        }) {
            return None;
        }
        let choices: Vec<ModelOptionChoice> =
            once_each(modes.available_modes.iter(), |mode| mode.id.as_str())
                .into_iter()
                .map(|mode| ModelOptionChoice {
                    id: ModelOptionChoiceId::new(&mode.id),
                    label: label(&mode.name, &mode.id),
                    description: mode.description.clone().filter(|text| !text.is_empty()),
                    availability: ModelAvailability::Available,
                })
                .collect();
        let current = choices
            .iter()
            .find(|choice| choice.id.as_str() == modes.current_mode_id)
            .map(|choice| choice.id.clone());
        let default = current
            .clone()
            .or_else(|| Some(choices.first()?.id.clone()))?;
        Some(MappedOption {
            descriptor: ModelOptionDescriptor {
                id,
                label: "Mode".to_owned(),
                description: None,
                role: ModelOptionRole::Mode,
                kind: ModelOptionKind::Select {
                    choices,
                    default: default.clone(),
                },
            },
            model_scoped: false,
            setter: OptionSetter::LegacyMode,
            current: current.map_or(ModelOptionValue::Unknown, |choice| {
                ModelOptionValue::Select { choice }
            }),
        })
    }

    /// The Models the session teaches the catalog: each it offers, the one it runs with every
    /// option it offers and every other with those belonging to the session. None is marked the
    /// default, which is the probe's to say ([`Self::probed_catalog`]) and never one session's.
    /// Empty where it offers none.
    pub(super) fn catalog(&self, provider: &ProviderId) -> Vec<ModelDescriptor> {
        let fully_known = self.running_or_first();
        let options = self.options();
        self.models()
            .iter()
            .map(|model| {
                let is_running = fully_known.as_deref() == Some(model.id.as_str());
                descriptor(
                    provider,
                    model,
                    false,
                    options
                        .iter()
                        .filter(|option| is_running || !option.model_scoped)
                        .map(|option| option.descriptor.clone())
                        .collect(),
                )
            })
            .collect()
    }

    /// What the catalog probe's session teaches: [`Self::catalog`], the Model it runs marked the
    /// Provider's default.
    pub(super) fn probed_catalog(&self, provider: &ProviderId) -> Vec<ModelDescriptor> {
        let default = self.running_or_first();
        let mut models = self.catalog(provider);
        for model in &mut models {
            model.is_default = default.as_deref() == Some(model.id.as_str());
        }
        models
    }

    /// The Model a catalog made of [`Self::catalog`] knows every option of: the one it runs.
    pub(super) fn fully_known_model(&self) -> Option<ModelId> {
        self.running_or_first().map(ModelId::new)
    }

    /// The one Model Shaman offers for a Provider naming none of its own, with every option the
    /// session offers.
    pub(super) fn stand_in(&self, provider: &ProviderId, id: &str) -> ModelDescriptor {
        let model = OfferedModel {
            id: id.to_owned(),
            name: "Default".to_owned(),
            description: None,
        };
        descriptor(
            provider,
            &model,
            true,
            self.options()
                .into_iter()
                .map(|option| option.descriptor)
                .collect(),
        )
    }

    /// What the session runs under, read against `requested`: the Model it runs now, and each
    /// option `requested` names at the value the session now has it at, where it still offers
    /// it. What the session does not say it runs stays as asked and is named unconfirmed — but
    /// for the Model of a session offering none, where there is nothing to choose.
    pub(super) fn effective(&self, requested: &AgentSelection) -> Effective {
        let mut unconfirmed = Vec::new();
        let model = match self.current_model() {
            Some(model) => ModelId::new(model),
            None => {
                if !self.models().is_empty() {
                    unconfirmed.push("the model".to_owned());
                }
                requested.model.clone()
            }
        };
        let options = self.options();
        let options = requested
            .options
            .iter()
            .filter_map(|selected| {
                let offered = options
                    .iter()
                    .find(|option| option.descriptor.id == selected.id)?;
                let value = match &offered.current {
                    ModelOptionValue::Unknown => {
                        unconfirmed.push(offered.descriptor.label.clone());
                        selected.value.clone()
                    }
                    current => current.clone(),
                };
                Some(ModelOptionSelection {
                    id: selected.id.clone(),
                    value,
                })
            })
            .collect();
        Effective {
            selection: AgentSelection {
                provider: requested.provider.clone(),
                model,
                options,
            },
            unconfirmed,
        }
    }
}

fn descriptor(
    provider: &ProviderId,
    model: &OfferedModel,
    is_default: bool,
    options: Vec<ModelOptionDescriptor>,
) -> ModelDescriptor {
    ModelDescriptor {
        provider: provider.clone(),
        id: ModelId::new(&model.id),
        display_name: label(&model.name, &model.id),
        description: model.description.clone().unwrap_or_default(),
        is_default,
        availability: ModelAvailability::Available,
        options,
        details: ModelDetails::default(),
    }
}

/// `items` without any whose key is blank or repeats an earlier one's, in order.
fn once_each<T>(items: impl IntoIterator<Item = T>, key: impl Fn(&T) -> &str) -> Vec<T> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| {
            let key = key(item);
            !key.is_empty() && seen.insert(key.to_owned())
        })
        .collect()
}

fn is_category(option: &SessionConfigOption, category: &str) -> bool {
    option.category.as_deref() == Some(category)
}

/// `name`, or `id` where the Provider gave no name.
fn label(name: &str, id: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        id.to_owned()
    } else {
        name.to_owned()
    }
}

/// One choice of a `select`, wherever in its groups it stands.
struct Choice {
    value: String,
    name: String,
    description: Option<String>,
}

/// A `select`'s choices, its groups flattened in the order the Provider lists them, each value
/// once.
fn choices(option: &SessionConfigOption) -> Vec<Choice> {
    let flattened = option.options.iter().flat_map(|entry| match entry {
        ConfigSelectEntry::Group { options, .. } => options.iter().collect::<Vec<_>>(),
        ConfigSelectEntry::Option(option) => vec![option],
        ConfigSelectEntry::Unknown(_) => Vec::new(),
    });
    once_each(flattened, |choice| choice.value.as_str())
        .into_iter()
        .map(|choice| Choice {
            value: choice.value.clone(),
            name: label(&choice.name, &choice.value),
            description: choice.description.clone().filter(|text| !text.is_empty()),
        })
        .collect()
}

/// A config option as a Model Option's kind, beside the value it has now; none for a kind Shaman
/// cannot offer, or a `select` with nothing to choose.
fn option_kind(option: &SessionConfigOption) -> Option<(ModelOptionKind, ModelOptionValue)> {
    match option.kind {
        ConfigOptionKind::Select => {
            let choices: Vec<ModelOptionChoice> = choices(option)
                .into_iter()
                .map(|choice| ModelOptionChoice {
                    id: ModelOptionChoiceId::new(choice.value),
                    label: choice.name,
                    description: choice.description,
                    availability: ModelAvailability::Available,
                })
                .collect();
            let current = choices
                .iter()
                .find(|choice| Some(choice.id.as_str()) == option.current_value.as_str())
                .map(|choice| choice.id.clone());
            let default = current
                .clone()
                .or_else(|| Some(choices.first()?.id.clone()))?;
            Some((
                ModelOptionKind::Select { choices, default },
                current.map_or(ModelOptionValue::Unknown, |choice| {
                    ModelOptionValue::Select { choice }
                }),
            ))
        }
        ConfigOptionKind::Boolean => {
            let current = option.current_value.as_bool();
            Some((
                ModelOptionKind::Toggle {
                    default: current.unwrap_or(false),
                },
                current.map_or(ModelOptionValue::Unknown, |enabled| {
                    ModelOptionValue::Toggle { enabled }
                }),
            ))
        }
        ConfigOptionKind::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn surface(setup: Value) -> Surface {
        Surface::from_setup(&serde_json::from_value(setup).expect("a setup response"))
    }

    fn provider() -> ProviderId {
        ProviderId::new("gemini")
    }

    fn ids(models: &[ModelDescriptor]) -> Vec<&str> {
        models.iter().map(|model| model.id.as_str()).collect()
    }

    fn option_ids(model: &ModelDescriptor) -> Vec<&str> {
        model
            .options
            .iter()
            .map(|option| option.id.as_str())
            .collect()
    }

    fn role_of(model: &ModelDescriptor, id: &str) -> ModelOptionRole {
        model
            .options
            .iter()
            .find(|option| option.id.as_str() == id)
            .unwrap_or_else(|| panic!("{id} is offered"))
            .role
    }

    fn agy() -> Value {
        json!({
            "sessionId": "s",
            "configOptions": [
                {
                    "id": "model", "name": "Model", "category": "model", "type": "select",
                    "currentValue": "pro",
                    "options": [
                        { "group": "gemini", "name": "Gemini", "options": [
                            { "value": "pro", "name": "Gemini Pro" },
                            { "value": "flash", "name": "Gemini Flash" }
                        ]},
                        { "value": "claude", "name": "Claude" }
                    ]
                },
                {
                    "id": "thinking_level", "name": "Thinking", "category": "thought_level",
                    "type": "select", "currentValue": "high",
                    "options": [{ "value": "low" }, { "value": "high", "name": "High" }]
                },
                {
                    "id": "mode", "name": "Mode", "category": "mode", "type": "select",
                    "currentValue": "default",
                    "options": [{ "value": "default" }, { "value": "yolo" }]
                },
                {
                    "id": "sandbox", "name": "Sandbox", "type": "boolean", "currentValue": true
                }
            ],
            "models": {
                "currentModelId": "legacy",
                "availableModels": [{ "modelId": "legacy" }]
            },
            "modes": {
                "currentModeId": "plan",
                "availableModes": [{ "id": "plan" }]
            }
        })
    }

    #[test]
    fn config_options_name_the_models_ahead_of_legacy_models_their_groups_flattened_in_order() {
        let catalog = surface(agy()).probed_catalog(&provider());

        assert_eq!(ids(&catalog), ["pro", "flash", "claude"]);
        assert_eq!(catalog[0].display_name, "Gemini Pro");
        assert!(
            catalog[0].is_default,
            "the Model the probe runs is the default"
        );
        assert!(!catalog[1].is_default);
        assert!(
            surface(agy())
                .catalog(&provider())
                .iter()
                .all(|model| !model.is_default),
            "what a session teaches marks no default"
        );
    }

    #[test]
    fn legacy_models_name_the_models_where_no_config_option_does() {
        let catalog = surface(json!({
            "models": {
                "currentModelId": "flash",
                "availableModels": [
                    { "modelId": "pro", "name": "Pro" },
                    { "modelId": "flash", "name": "Flash" }
                ]
            }
        }))
        .probed_catalog(&provider());

        assert_eq!(ids(&catalog), ["pro", "flash"]);
        assert!(catalog[1].is_default);
        assert_eq!(
            surface(json!({ "models": { "currentModelId": "flash", "availableModels": [] } }))
                .model_setter(),
            Some(ModelSetter::Legacy)
        );
    }

    #[test]
    fn model_scoped_options_go_to_the_current_model_and_session_scoped_ones_to_every_model() {
        let catalog = surface(agy()).catalog(&provider());

        assert_eq!(
            option_ids(&catalog[0]),
            ["thinking_level", "mode", "sandbox"]
        );
        assert_eq!(
            option_ids(&catalog[1]),
            ["mode", "sandbox"],
            "a Model not yet run is taught only what belongs to the session"
        );
        assert_eq!(
            role_of(&catalog[0], "thinking_level"),
            ModelOptionRole::ReasoningEffort
        );
        assert_eq!(role_of(&catalog[0], "mode"), ModelOptionRole::Mode);
        assert_eq!(role_of(&catalog[0], "sandbox"), ModelOptionRole::Other);
        assert!(
            matches!(
                catalog[0].options[2].kind,
                ModelOptionKind::Toggle { default: true }
            ),
            "a boolean is a toggle"
        );
        crate::provider::validate_models(&catalog).expect("the catalog is admissible");
    }

    #[test]
    fn config_options_take_precedence_over_legacy_modes_which_stand_in_only_without_a_mode() {
        let with_mode = surface(agy()).options();
        assert_eq!(
            with_mode
                .iter()
                .filter(|option| option.descriptor.role == ModelOptionRole::Mode)
                .count(),
            1
        );
        assert!(
            with_mode
                .iter()
                .all(|option| option.setter != OptionSetter::LegacyMode),
            "a config option of category mode leaves the legacy modes unread"
        );

        let legacy = surface(json!({
            "configOptions": [{
                "id": "effort", "category": "thought_level", "type": "select",
                "currentValue": "low", "options": [{ "value": "low" }]
            }],
            "modes": {
                "currentModeId": "auto_edit",
                "availableModes": [
                    { "id": "default", "name": "Default" },
                    { "id": "auto_edit", "name": "Auto edit" }
                ]
            }
        }))
        .options();
        let mode = legacy
            .iter()
            .find(|option| option.descriptor.role == ModelOptionRole::Mode)
            .expect("the legacy modes stand for a Mode");
        assert_eq!(mode.descriptor.id.as_str(), LEGACY_MODE_ID);
        assert_eq!(mode.setter, OptionSetter::LegacyMode);
        assert!(!mode.model_scoped);
        assert_eq!(
            mode.current,
            ModelOptionValue::Select {
                choice: ModelOptionChoiceId::new("auto_edit")
            }
        );
    }

    #[test]
    fn a_role_already_taken_is_an_other_but_a_second_mode_is_dropped() {
        let options = surface(json!({
            "configOptions": [
                { "id": "effort", "category": "thought_level", "type": "select",
                  "currentValue": "a", "options": [{ "value": "a" }] },
                { "id": "budget", "category": "thought_level", "type": "select",
                  "currentValue": "b", "options": [{ "value": "b" }] },
                { "id": "fast", "category": "speed", "type": "boolean", "currentValue": false },
                { "id": "persona", "category": "mode", "type": "select",
                  "currentValue": "code", "options": [{ "value": "code" }] },
                { "id": "approvals", "category": "mode", "type": "select",
                  "currentValue": "yolo", "options": [{ "value": "yolo" }] },
                { "id": "tuning", "category": "model_config", "type": "select",
                  "currentValue": "x", "options": [{ "value": "x" }] },
                { "id": "odd", "type": "slider", "currentValue": 3 }
            ]
        }))
        .options();

        let roles: Vec<(&str, ModelOptionRole, bool)> = options
            .iter()
            .map(|option| {
                (
                    option.descriptor.id.as_str(),
                    option.descriptor.role,
                    option.model_scoped,
                )
            })
            .collect();
        assert_eq!(
            roles,
            [
                ("effort", ModelOptionRole::ReasoningEffort, true),
                ("budget", ModelOptionRole::Other, true),
                ("fast", ModelOptionRole::Speed, true),
                ("persona", ModelOptionRole::Mode, false),
                ("tuning", ModelOptionRole::Other, true),
            ]
        );
    }

    #[test]
    fn a_config_option_spelled_routing_tier_is_escaped_and_never_a_routing_tier() {
        let live = surface(json!({
            "configOptions": [
                { "id": "model", "category": "model", "type": "select", "currentValue": "m",
                  "options": [{ "value": "m" }] },
                { "id": "routing_tier", "type": "select", "currentValue": "fast",
                  "options": [{ "value": "fast" }, { "value": "slow" }] },
                { "id": "acp:odd", "type": "boolean", "currentValue": false }
            ]
        }));
        let catalog = live.catalog(&provider());

        assert_eq!(option_ids(&catalog[0]), ["acp:routing_tier", "acp:acp:odd"]);
        assert!(
            catalog[0]
                .options
                .iter()
                .all(|option| option.role != ModelOptionRole::RoutingTier)
        );
        crate::provider::validate_models(&catalog).expect("nothing else goes by routing_tier");
        let setters: Vec<OptionSetter> = live
            .options()
            .into_iter()
            .map(|option| option.setter)
            .collect();
        assert_eq!(
            setters,
            [
                OptionSetter::Config {
                    config_id: "routing_tier".to_owned(),
                    boolean: false
                },
                OptionSetter::Config {
                    config_id: "acp:odd".to_owned(),
                    boolean: true
                },
            ],
            "each is set at the Provider by its own ID"
        );
    }

    #[test]
    fn a_session_naming_no_model_teaches_none_and_its_stand_in_carries_every_option() {
        let quiet = surface(json!({
            "configOptions": [{
                "id": "mode", "category": "mode", "type": "select", "currentValue": "plan",
                "options": [{ "value": "plan" }, { "value": "code" }]
            }]
        }));

        assert!(quiet.catalog(&provider()).is_empty());
        let stand_in = quiet.stand_in(&provider(), "default");
        assert_eq!(stand_in.id.as_str(), "default");
        assert!(stand_in.is_default);
        assert_eq!(option_ids(&stand_in), ["mode"]);
    }

    #[test]
    fn the_effective_selection_is_what_the_session_runs_of_what_was_asked() {
        let mut live = surface(agy());
        live.replace_config_options(
            serde_json::from_value(json!([
                { "id": "model", "category": "model", "type": "select", "currentValue": "flash",
                  "options": [{ "value": "pro" }, { "value": "flash" }] },
                { "id": "mode", "category": "mode", "type": "select", "currentValue": "yolo",
                  "options": [{ "value": "default" }, { "value": "yolo" }] }
            ]))
            .unwrap(),
        );
        let requested = AgentSelection {
            provider: provider(),
            model: ModelId::new("pro"),
            options: vec![
                ModelOptionSelection {
                    id: ModelOptionId::new("mode"),
                    value: ModelOptionValue::Select {
                        choice: ModelOptionChoiceId::new("default"),
                    },
                },
                ModelOptionSelection {
                    id: ModelOptionId::new("thinking_level"),
                    value: ModelOptionValue::Select {
                        choice: ModelOptionChoiceId::new("high"),
                    },
                },
            ],
        };

        let Effective {
            selection: effective,
            unconfirmed,
        } = live.effective(&requested);

        assert!(unconfirmed.is_empty());
        assert_eq!(effective.model.as_str(), "flash");
        assert_eq!(
            effective.options,
            [ModelOptionSelection {
                id: ModelOptionId::new("mode"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new("yolo"),
                },
            }],
            "an option the session no longer offers is dropped"
        );
    }

    #[test]
    fn a_recalled_surface_knows_what_is_offered_and_not_what_any_of_it_is_set_to() {
        let recalled = surface(agy()).recalled();
        let requested = AgentSelection {
            provider: provider(),
            model: ModelId::new("flash"),
            options: vec![ModelOptionSelection {
                id: ModelOptionId::new("mode"),
                value: ModelOptionValue::Select {
                    choice: ModelOptionChoiceId::new("yolo"),
                },
            }],
        };

        assert!(
            recalled.offers_model("flash"),
            "which Models there are is kept"
        );
        assert_eq!(recalled.current_model(), None, "which one runs is not");
        assert!(
            recalled
                .options()
                .iter()
                .all(|option| option.current == ModelOptionValue::Unknown),
            "nor what any option is set to"
        );
        let effective = recalled.effective(&requested);
        assert_eq!(
            effective.selection, requested,
            "what is unknown stays as asked"
        );
        assert_eq!(
            effective.unconfirmed,
            ["the model", "Mode"],
            "and is named unconfirmed"
        );
        assert!(!Surface::default().says_anything());
        assert!(recalled.says_anything());
    }

    #[test]
    fn a_session_offering_no_model_leaves_nothing_of_its_model_unconfirmed() {
        let requested = AgentSelection {
            provider: provider(),
            model: ModelId::new("default"),
            options: Vec::new(),
        };

        let effective = Surface::default().effective(&requested);

        assert_eq!(effective.selection, requested);
        assert!(effective.unconfirmed.is_empty());
    }
}
