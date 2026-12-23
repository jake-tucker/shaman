//! Choosing the Agent a Session begun from the Landing gets: the model
//! selector that stands on the Landing where its Server names an Agent and
//! its Model Catalog is in hand.
//!
//! A few whole combinations stand on the Landing as tiles, each a Model with
//! a value for each of its Model Options: the Server's own first, then the
//! ones this phone most recently began a Session with there, three at most.
//! One tap takes a tile whole. "Other model" opens a sheet listing every
//! Provider's Models, searched by name, with the Model Options of the Model
//! chosen at its foot; what is chosen there stands among the tiles at once,
//! and is kept as a recent only once a Session is begun with it: once its
//! Server answers with the Session it made, or is found holding it after an
//! asking whose answer never came, and never for one refused. The Server's
//! own combination, however it is come back to, is nothing chosen, and a
//! Session begun with it names no Agent.
//!
//! What is chosen on a window's Landing stands there until it is changed, on
//! whichever Remote offers it, and the phone remembers it for the windows made
//! after; where the Remote does not offer it, the Server's own stands. While
//! it is not known whether the Remote offers it, neither stands and nothing
//! begins ([`Waits`]), so that what is shown is what a Session begins with.
//! With nothing chosen, nothing stands to be chosen where the Server names no
//! Agent, has yet to say, or is too old to say, or before its catalog is in
//! hand: the Landing shows what it says, or nothing. Nor is anything chosen
//! where the Server lets this phone begin no Session.
//!
//! Where the Server holds this phone's work to a limit, it takes none of the
//! modes an ACP Provider's Model may offer (ADR-0107). The mode stands at the
//! sheet's foot all the same, saying why it cannot be chosen, and nothing
//! that stands, is begun with or is kept names one: not the Server's own
//! combination, which a Session gets without its mode, nor one chosen or kept
//! while a mode was allowed, which names it again once it is allowed again.

use shaman_client_model::{
    model_picker::{ModelOffer, compact_count, in_picker_order, price_glyph, why_unread},
    remote_access::RemoteAccess,
};
use shaman_protocol::{
    AgentSelection, ModelAvailability, ModelDescriptor, ModelOptionDescriptor, ModelOptionKind,
    ModelOptionSelection, ModelOptionValue, ModelPriceCategory, NewSessionAgent,
    ProviderCatalogStatus, ProviderModelCatalog,
};

use crate::{ActError, beginning::selection_parts, providers::Providers};

/// How many tiles stand on the Landing at most.
const TILES: usize = 3;

/// How many combinations are kept for each Remote: more than stand, so that
/// one its catalog no longer offers leaves another in its place.
const KEPT: usize = 8;

/// What the offer beneath the tiles reads.
const OTHER: &str = "Other model";

/// What marks the tile of the Server's own combination.
const DEFAULT: &str = "default";

/// What the sheet's navigation bar reads.
const SHEET_TITLE: &str = "Model";

/// What the sheet's search field says while empty.
const SEARCH: &str = "Models";

/// What the sheet says where no Model matches what it is searched for.
const NOTHING_MATCHES: &str = "No models match";

/// Why a Model reads unavailable where its catalog says no more than that.
const UNAVAILABLE: &str = "Unavailable";

/// The model selector of the Landing, whole on every change.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelSelector {
    /// The combinations one tap chooses, the Server's own first: three at
    /// most, one of them chosen.
    pub tiles: Vec<ModelTile>,
    /// What the offer to choose any other Model reads: "Other model".
    pub other: String,
    /// What that offer's sheet lists.
    pub sheet: ModelSheet,
}

/// A whole combination, a Model and a value for each of its Model Options,
/// as a tile of the Landing.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelTile {
    /// Which combination it is, as Swift hands it back to choose it.
    pub id: String,
    /// The glyph of its Provider, where it has one.
    pub glyph: Option<String>,
    /// Its Model's name.
    pub name: String,
    /// Its Provider's name and what is chosen of its Model Options, as the
    /// Agent line words them, ending "default" where it is the Server's own.
    pub detail: String,
    pub chosen: bool,
}

/// What the sheet behind "Other model" lists: every Provider's Models, as
/// searched, and the Model Options of the Model chosen.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelSheet {
    /// What its navigation bar reads: "Model".
    pub title: String,
    /// What its search field says while empty.
    pub search: String,
    /// Each Provider with a Model to list, in its catalog's order.
    pub providers: Vec<ModelSection>,
    /// Said where it is searched for something no Model matches.
    pub nothing: Option<String>,
    /// The Model Options of the Model chosen, as its foot stands them.
    pub options: Vec<ModelOptionRow>,
}

/// A Provider's Models, as a section of the sheet.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelSection {
    /// Which Provider it is.
    pub id: String,
    /// Its glyph, where it has one.
    pub glyph: Option<String>,
    pub name: String,
    pub models: Vec<ModelRow>,
}

/// A Model, as a row of the sheet.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelRow {
    /// Which Model it is, as Swift hands it back to choose it.
    pub id: String,
    pub name: String,
    /// The line beneath its name: why it cannot be chosen, where it cannot,
    /// and otherwise what its Provider says of it, where it says anything.
    pub line: Option<String>,
    /// Its price category and context window, as far as its catalog says
    /// either: "$$$ · 1M".
    pub facts: Option<String>,
    pub chosen: bool,
    /// Whether it can be chosen: where not, its row is dimmed and takes no
    /// tap.
    pub available: bool,
}

/// A Model Option of the Model chosen, as a row at the sheet's foot.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelOptionRow {
    /// Which option it is, as Swift hands it back to set it.
    pub id: String,
    pub label: String,
    pub control: ModelOptionControl,
    /// Why it cannot be set, where its Server does not let this phone set
    /// it: said beneath it, its control disabled.
    pub why_not_allowed: Option<String>,
}

/// How a Model Option is set.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ModelOptionControl {
    /// One of several, from a menu.
    Select {
        choices: Vec<ModelOptionChoiceRow>,
        /// The choice made, by its `id`.
        chosen: String,
    },
    /// On or off, by a switch.
    Toggle { on: bool },
}

/// One choice of a Model Option chosen from a menu.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ModelOptionChoiceRow {
    /// Which choice it is, as Swift hands it back to make it.
    pub id: String,
    pub label: String,
    /// Whether it can be made now.
    pub available: bool,
}

/// What a window holds of the choosing, as its Landing is drawn.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Choosing<'a> {
    /// The combination chosen, where one was: none stands for the Server's
    /// own.
    pub chosen: Option<&'a AgentSelection>,
    /// The combinations Sessions were most recently begun with on the
    /// Remote, the latest first.
    pub recents: &'a [AgentSelection],
    /// What the sheet is searched for.
    pub query: &'a str,
}

/// `selection`, as a Remote whose catalog reads `providers` and which lets
/// this phone do what `access` says takes it: naming no mode where it takes
/// none.
pub(crate) fn as_allowed(
    selection: &AgentSelection,
    providers: &Providers,
    access: &RemoteAccess,
) -> AgentSelection {
    let model = providers
        .catalog()
        .and_then(|catalog| catalog.model(&selection.provider, &selection.model));
    match model {
        Some(model) => access.without_refused_modes(selection.clone(), model),
        None => selection.clone(),
    }
}

/// Why a Session is not begun yet with the combination chosen: it is not
/// known whether the Remote offers it, and it gives way to no other in
/// silence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Waits {
    /// Its Models are still to be read.
    Loading,
    /// They could not be, as this says.
    Unread(String),
}

impl Waits {
    /// Of Models that could not be read for `unread`, or are still to be.
    fn of(unread: Option<&str>) -> Self {
        unread.map_or(Self::Loading, |why| Self::Unread(why.to_owned()))
    }
}

/// Why nothing can be begun with `chosen` yet on a Remote that offers `offer`,
/// or whose catalog is not in hand, as it can't be read where `unread` says
/// why. None where nothing is chosen, which its Server gives its own.
pub(crate) fn waits(
    chosen: Option<&AgentSelection>,
    offer: Option<&Offer>,
    unread: Option<&str>,
) -> Option<Waits> {
    let chosen = chosen?;
    match offer {
        Some(offer) => offer.waits(chosen),
        None => Some(Waits::of(unread)),
    }
}

/// What a Remote offers a Session begun on it to run on: the Agent it would
/// give one that names none, its Model Catalog, and what of that it lets
/// this phone choose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    /// The Agent it would give one that names none, where it says and its
    /// catalog lists that Agent's Model.
    default: Option<AgentSelection>,
    providers: Providers,
    access: RemoteAccess,
}

impl Offer {
    /// What a Remote that says a new Session would get `agent`, whose
    /// catalog reads `providers`, and which lets this phone do what `access`
    /// says, offers; none where it lets it begin no Session, or where its
    /// catalog is not in hand.
    pub fn of(
        agent: Option<&NewSessionAgent>,
        providers: &Providers,
        access: &RemoteAccess,
    ) -> Option<Self> {
        let catalog = providers.catalog().filter(|_| access.operates())?;
        let default = match agent {
            Some(NewSessionAgent::Agent(default)) => catalog
                .model(&default.provider, &default.model)
                .map(|_| as_allowed(default, providers, access)),
            Some(NewSessionAgent::NoAgent) | None => None,
        };
        Some(Self {
            default,
            providers: providers.clone(),
            access: access.clone(),
        })
    }

    /// `selection`, as this Remote takes it from this phone.
    fn allowed(&self, selection: &AgentSelection) -> AgentSelection {
        as_allowed(selection, &self.providers, &self.access)
    }

    fn sections(&self) -> &[ProviderModelCatalog] {
        self.providers
            .catalog()
            .map_or(&[], |catalog| catalog.providers.as_slice())
    }

    fn model(&self, selection: &AgentSelection) -> Option<&ModelDescriptor> {
        self.providers
            .catalog()?
            .model(&selection.provider, &selection.model)
    }

    /// What the Remote makes of `selection`, wherever it was chosen, by the
    /// rule every Client shares; and one whose Model cannot be used there now,
    /// which the sheet says why of, is not offered.
    fn judged(&self, selection: &AgentSelection) -> ModelOffer {
        let hosted = self
            .sections()
            .iter()
            .find(|hosted| hosted.provider == selection.provider);
        let of_catalog = hosted.map(|hosted| (&hosted.status, hosted.models.as_slice()));
        match ModelOffer::of(selection, of_catalog, &self.access) {
            ModelOffer::Offered(_)
                if hosted
                    .zip(self.model(selection))
                    .is_none_or(|(hosted, model)| unavailable(hosted, model).is_some()) =>
            {
                ModelOffer::NotOffered
            }
            judged => judged,
        }
    }

    /// `recent`, a combination kept, as the Remote takes it now, where it
    /// still offers the whole of it but a mode this phone may not set.
    fn whole(&self, recent: &AgentSelection) -> Option<AgentSelection> {
        let allowed = self.allowed(recent);
        matches!(self.judged(&allowed), ModelOffer::Offered(offered) if offered == allowed)
            .then_some(allowed)
    }

    /// Which combination `selection` is, however it spells it: its Model
    /// and the value each of that Model's options stands at, its own where
    /// `selection` names none.
    fn key(&self, selection: &AgentSelection) -> String {
        let mut key = model_id(&selection.provider, &selection.model);
        for option in self
            .model(selection)
            .into_iter()
            .flat_map(|model| &model.options)
        {
            let value = match value(option, selection) {
                Some(ModelOptionValue::Select { choice }) => choice.as_str().to_owned(),
                Some(ModelOptionValue::Toggle { enabled }) => enabled.to_string(),
                _ => continue,
            };
            key.push_str(&format!(";{}={value}", option.id.as_str()));
        }
        key
    }

    /// `chosen` as its Remote takes it now, without the options its Model
    /// does not have there, where the catalog still offers that Model: what a
    /// Session begun now names as its Agent, none leaving it to its Server.
    /// One told from the Server's own by nothing but what is left out is the
    /// Server's own.
    pub fn named(&self, chosen: Option<&AgentSelection>) -> Option<AgentSelection> {
        match self.judged(chosen?) {
            ModelOffer::Offered(offered) => self.choice(offered),
            ModelOffer::NotOffered | ModelOffer::NotKnown => None,
        }
    }

    /// The combination a Session begun now begins with, as far as is known:
    /// `chosen`, where the catalog still offers it, and the Server's own where
    /// it does not or nothing is; none while it is not known whether it does.
    pub fn standing(&self, chosen: Option<&AgentSelection>) -> Option<AgentSelection> {
        match chosen.map(|chosen| self.judged(chosen)) {
            Some(ModelOffer::NotKnown) => None,
            Some(ModelOffer::Offered(offered)) => {
                self.choice(offered).or_else(|| self.default.clone())
            }
            Some(ModelOffer::NotOffered) | None => self.default.clone(),
        }
    }

    /// Why nothing can be begun with `chosen` yet, where it is not known
    /// whether the Remote offers it.
    fn waits(&self, chosen: &AgentSelection) -> Option<Waits> {
        if self.judged(chosen) != ModelOffer::NotKnown {
            return None;
        }
        let unread = self
            .sections()
            .iter()
            .find(|hosted| hosted.provider == chosen.provider)
            .and_then(|hosted| why_unread(&hosted.status));
        Some(Waits::of(unread))
    }

    /// Whether the Server's own combination can be chosen among the tiles.
    pub fn stands_the_servers_own(&self) -> bool {
        self.default.is_some()
    }

    /// Holds `agent`, what a Session being begun was to name, and `used`,
    /// what it was to run on, to what its Remote takes by now: neither names
    /// a mode where it takes none, and what is the Server's own without one
    /// is left to it.
    pub fn hold(&self, agent: &mut Option<AgentSelection>, used: Option<&mut AgentSelection>) {
        if let Some(named) = agent {
            let allowed = self.allowed(named);
            if allowed != *named {
                *agent = self.choice(allowed);
            }
        }
        if let Some(used) = used {
            *used = self.allowed(used);
        }
    }

    /// The combinations the tiles stand, the Server's own first, then the
    /// ones kept that the catalog still offers; what is chosen stands second
    /// where it would not stand otherwise.
    fn combinations(&self, choosing: Choosing<'_>) -> Vec<AgentSelection> {
        let mut keys = Vec::new();
        let mut tiles = Vec::new();
        let kept = choosing
            .recents
            .iter()
            .filter_map(|recent| self.whole(recent));
        for selection in self.default.iter().cloned().chain(kept) {
            let key = self.key(&selection);
            if !keys.contains(&key) {
                keys.push(key);
                tiles.push(selection);
            }
        }
        tiles.truncate(TILES);
        keys.truncate(TILES);
        if let Some(standing) = self.standing(choosing.chosen)
            && !keys.contains(&self.key(&standing))
        {
            tiles.insert(usize::from(self.default.is_some()), standing);
            tiles.truncate(TILES);
        }
        tiles
    }

    /// Whether any Model it lists can be chosen now.
    pub fn has_a_model(&self) -> bool {
        self.sections().iter().any(|hosted| {
            hosted
                .models
                .iter()
                .any(|model| unavailable(hosted, model).is_none())
        })
    }

    /// The selector as `choosing` stands; none where there is nothing to
    /// choose beside: no combination stands, and it is not that what was chosen
    /// is yet to be known of while another Model could be.
    pub fn selector(&self, choosing: Choosing<'_>) -> Option<ModelSelector> {
        let standing = self.standing(choosing.chosen);
        let waits = choosing
            .chosen
            .is_some_and(|chosen| self.waits(chosen).is_some());
        if standing.is_none() && self.default.is_none() && !(waits && self.has_a_model()) {
            return None;
        }
        let chosen = standing.as_ref().map(|standing| self.key(standing));
        let tiles = self
            .combinations(choosing)
            .into_iter()
            .enumerate()
            .map(|(index, selection)| {
                let parts = selection_parts(&selection, &self.providers);
                let id = self.key(&selection);
                ModelTile {
                    chosen: Some(&id) == chosen.as_ref(),
                    id,
                    glyph: parts.provider.glyph,
                    name: parts.model,
                    detail: std::iter::once(parts.provider.name)
                        .chain(parts.choices)
                        .chain((index == 0 && self.default.is_some()).then(|| DEFAULT.to_owned()))
                        .collect::<Vec<_>>()
                        .join(" · "),
                }
            })
            .collect();
        let query = choosing.query.trim().to_lowercase();
        let providers = self
            .sections()
            .iter()
            .filter_map(|hosted| {
                let named = self.providers.named(&hosted.provider);
                let provider_matches = named.name.to_lowercase().contains(&query);
                let models = hosted
                    .models
                    .iter()
                    .filter(|model| {
                        provider_matches || model.display_name.to_lowercase().contains(&query)
                    })
                    .map(|model| {
                        let unavailable = unavailable(hosted, model);
                        ModelRow {
                            id: model_id(&model.provider, &model.id),
                            name: model.display_name.clone(),
                            available: unavailable.is_none(),
                            line: unavailable.or_else(|| {
                                Some(model.description.trim().to_owned())
                                    .filter(|about| !about.is_empty())
                            }),
                            facts: facts(model),
                            chosen: standing.as_ref().is_some_and(|standing| {
                                model.provider == standing.provider && model.id == standing.model
                            }),
                        }
                    })
                    .collect::<Vec<_>>();
                (!models.is_empty()).then_some(ModelSection {
                    id: hosted.provider.as_str().to_owned(),
                    glyph: named.glyph,
                    name: named.name,
                    models,
                })
            })
            .collect::<Vec<_>>();
        Some(ModelSelector {
            tiles,
            other: OTHER.to_owned(),
            sheet: ModelSheet {
                title: SHEET_TITLE.to_owned(),
                search: SEARCH.to_owned(),
                nothing: providers.is_empty().then(|| NOTHING_MATCHES.to_owned()),
                providers,
                options: standing
                    .map(|standing| self.option_rows(&standing))
                    .unwrap_or_default(),
            },
        })
    }

    /// The options of the Model of `standing` as the sheet's foot stands
    /// them, in the order every option picker lists them, leaving out any of
    /// a kind this build does not know. One the Remote does not let this
    /// phone set says why, and offers no choice.
    fn option_rows(&self, standing: &AgentSelection) -> Vec<ModelOptionRow> {
        let Some(model) = self.model(standing) else {
            return Vec::new();
        };
        in_picker_order(&model.options)
            .into_iter()
            .filter_map(|option| {
                let why_not_allowed = self.access.why_option_not_allowed(option);
                let control = match (&option.kind, value(option, standing)?) {
                    (
                        ModelOptionKind::Select { choices, .. },
                        ModelOptionValue::Select { choice },
                    ) => ModelOptionControl::Select {
                        choices: choices
                            .iter()
                            .map(|offered| ModelOptionChoiceRow {
                                id: offered.id.as_str().to_owned(),
                                label: offered.label.clone(),
                                available: offered.availability == ModelAvailability::Available
                                    && why_not_allowed.is_none(),
                            })
                            .collect(),
                        chosen: choice.as_str().to_owned(),
                    },
                    (ModelOptionKind::Toggle { .. }, ModelOptionValue::Toggle { enabled }) => {
                        ModelOptionControl::Toggle { on: enabled }
                    }
                    _ => return None,
                };
                Some(ModelOptionRow {
                    id: option.id.as_str().to_owned(),
                    label: option.label.clone(),
                    control,
                    why_not_allowed,
                })
            })
            .collect()
    }

    /// What choosing the tile `id` names chooses, as the tiles stand for
    /// `choosing`: none for the Server's own, which a Session that names no
    /// Agent gets.
    pub fn tile(
        &self,
        id: &str,
        choosing: Choosing<'_>,
    ) -> Result<Option<AgentSelection>, ActError> {
        let chosen = self
            .combinations(choosing)
            .into_iter()
            .find(|selection| self.key(selection) == id)
            .ok_or_else(no_longer_offered)?;
        Ok(self.choice(chosen))
    }

    /// `selection` without any option of a kind this build does not know,
    /// which is left to its Server.
    fn known(&self, mut selection: AgentSelection) -> AgentSelection {
        let model = self.model(&selection);
        selection.options.retain(|chosen| {
            chosen.value != ModelOptionValue::Unknown
                && !model.is_some_and(|model| {
                    model.options.iter().any(|option| {
                        option.id == chosen.id && option.kind == ModelOptionKind::Unknown
                    })
                })
        });
        selection
    }

    /// What choosing `selection` holds as chosen, by whichever way it was
    /// chosen: it, without what this build does not know of it, or none
    /// where it is the Server's own combination, which a Session that names
    /// no Agent gets.
    fn choice(&self, selection: AgentSelection) -> Option<AgentSelection> {
        let selection = self.known(selection);
        let own = self.default.as_ref().map(|own| self.key(own));
        (Some(self.key(&selection)) != own).then_some(selection)
    }

    /// What choosing the Model the sheet's row `id` names chooses, where
    /// `chosen` was chosen before: that Model with each of its options at
    /// its own value, or what was chosen, where it is that Model already;
    /// none where that is the Server's own combination.
    pub fn choosing_model(
        &self,
        id: &str,
        chosen: Option<&AgentSelection>,
    ) -> Result<Option<AgentSelection>, ActError> {
        let (hosted, model) = self
            .sections()
            .iter()
            .flat_map(|hosted| hosted.models.iter().map(move |model| (hosted, model)))
            .find(|(_, model)| model_id(&model.provider, &model.id) == id)
            .ok_or_else(no_longer_offered)?;
        if let Some(why) = unavailable(hosted, model) {
            return Err(ActError::Invalid { message: why });
        }
        if let Some(standing) = self.standing(chosen)
            && standing.provider == model.provider
            && standing.model == model.id
        {
            return Ok(self.choice(standing));
        }
        // Which names no option only the user chooses, a mode among them.
        Ok(self.choice(model.default_agent_selection()))
    }

    /// `recents` with `used`, the combination a Session was just begun
    /// with, first among them, and no more of them than are kept.
    /// The same combination spelled another way is the same one, and an
    /// option of a kind this build does not know is not kept.
    pub fn used(&self, recents: &mut Vec<AgentSelection>, used: AgentSelection) {
        let used = self.known(used);
        let key = self.key(&used);
        recents.retain(|recent| self.key(recent) != key);
        recents.insert(0, used);
        recents.truncate(KEPT);
    }

    /// What was `chosen` with its Model's option `option` set to `value`;
    /// none where that is the Server's own combination. Refused, saying why,
    /// where the Remote does not let this phone set it.
    pub fn setting(
        &self,
        chosen: Option<&AgentSelection>,
        option: &str,
        value: OptionSet<'_>,
    ) -> Result<Option<AgentSelection>, ActError> {
        let mut selection = self.standing(chosen).ok_or_else(no_longer_offered)?;
        let descriptor = self
            .model(&selection)
            .and_then(|model| {
                model
                    .options
                    .iter()
                    .find(|offered| offered.id.as_str() == option)
            })
            .ok_or_else(no_longer_offered)?;
        if let Some(message) = self.access.why_option_not_allowed(descriptor) {
            return Err(ActError::Forbidden { message });
        }
        let value = match (&descriptor.kind, value) {
            (ModelOptionKind::Select { choices, .. }, OptionSet::Choice(choice)) => choices
                .iter()
                .find(|offered| offered.id.as_str() == choice)
                .filter(|offered| offered.availability == ModelAvailability::Available)
                .map(|offered| ModelOptionValue::Select {
                    choice: offered.id.clone(),
                }),
            (ModelOptionKind::Toggle { .. }, OptionSet::Toggle(enabled)) => {
                Some(ModelOptionValue::Toggle { enabled })
            }
            _ => None,
        }
        .ok_or_else(no_longer_offered)?;
        match selection
            .options
            .iter_mut()
            .find(|held| held.id == descriptor.id)
        {
            Some(held) => held.value = value,
            None => selection.options.push(ModelOptionSelection {
                id: descriptor.id.clone(),
                value,
            }),
        }
        Ok(self.choice(selection))
    }
}

#[cfg(test)]
impl Offer {
    /// What a Remote whose own Agent is `default` offers, its catalog not
    /// looked at.
    pub(crate) fn naming(default: AgentSelection) -> Self {
        Self {
            default: Some(default),
            providers: crate::providers::UNCATALOGUED.clone(),
            access: RemoteAccess::unnamed(None),
        }
    }
}

/// What a Model Option is set to.
#[derive(Clone, Copy, Debug)]
pub(crate) enum OptionSet<'a> {
    /// The choice of this identity.
    Choice(&'a str),
    Toggle(bool),
}

fn no_longer_offered() -> ActError {
    ActError::Gone {
        message: "That is no longer offered".to_owned(),
    }
}

/// Which Model a row is, by its Provider and its own identity.
fn model_id(provider: &shaman_protocol::ProviderId, model: &shaman_protocol::ModelId) -> String {
    format!("{}/{}", provider.as_str(), model.as_str())
}

/// The value `option` stands at in `selection`: the one it names, where it
/// is of the option's kind, and the option's own otherwise.
fn value(option: &ModelOptionDescriptor, selection: &AgentSelection) -> Option<ModelOptionValue> {
    selection
        .options
        .iter()
        .find(|chosen| chosen.id == option.id)
        .map(|chosen| chosen.value.clone())
        .filter(|value| {
            matches!(
                (&option.kind, value),
                (
                    ModelOptionKind::Select { .. },
                    ModelOptionValue::Select { .. }
                ) | (
                    ModelOptionKind::Toggle { .. },
                    ModelOptionValue::Toggle { .. }
                )
            )
        })
        .or_else(|| Some(option.default_selection().value))
        .filter(|value| *value != ModelOptionValue::Unknown)
}

/// Why `model` cannot be chosen, where it cannot: what its Provider's
/// catalog says keeps the whole Provider from use, or that it is
/// unavailable, which is all a catalog says of one Model.
fn unavailable(hosted: &ProviderModelCatalog, model: &ModelDescriptor) -> Option<String> {
    if let ProviderCatalogStatus::Unavailable { message, .. } = &hosted.status {
        return Some(message.clone());
    }
    (model.availability != ModelAvailability::Available).then(|| UNAVAILABLE.to_owned())
}

/// What the catalog says of the price category and the context window of
/// `model`, as far as it says either.
fn facts(model: &ModelDescriptor) -> Option<String> {
    let price = model
        .details
        .price_category
        .filter(|category| *category != ModelPriceCategory::Unknown)
        .map(|category| price_glyph(category).to_owned());
    let context = model.details.context_window_tokens.map(compact_count);
    let facts = price
        .into_iter()
        .chain(context)
        .collect::<Vec<_>>()
        .join(" · ");
    (!facts.is_empty()).then_some(facts)
}

#[cfg(test)]
mod tests;
