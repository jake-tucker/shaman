//! The Model picker: the Agent Selection list in an overlay of its own, the
//! catalog listings it asks for, and the latest catalog heard for each Outlook.

use std::collections::HashMap;

use crate::{
    protocol::{
        AgentSelection, ModelCatalog, ModelDescriptor, ModelId, ModelOptionKind, ModelOptionRole,
        ModelOptionValue, Origin, ProviderCatalogStatus, ProviderId, ProviderKind, SettingMutation,
    },
    theme::Theme,
};

use super::{
    ModelListRequest,
    agent_selection_list::{
        AgentSelectionLines, AgentSelectionList, InForce, ListKeys, ProviderModels, RowLayout,
        default_model, normalize_catalog,
    },
};

/// What the Model a reader picks here is for. The picker is one list of Models
/// however it was opened; where its answer goes is the opener's question, asked
/// when the picker opens rather than guessed at when it closes.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum ModelPickerPurpose {
    /// The Agent this Session — or the Landing — will converse with.
    #[default]
    AgentSelection,
    /// One Setting holding an Agent Selection, pinned through the mutation the
    /// Setting itself supplied. The picker knows nothing about which Setting:
    /// it carries the pin and hands the choice to it.
    Setting(fn(AgentSelection) -> SettingMutation),
}

/// The presentation metadata known when an Outlook's current Agent Selection
/// became the one in force. It is the fallback a summary uses while no catalog
/// the picker holds names the Model — after an Outlook turn clears the caches,
/// most of all. Whenever a catalog does name it, the catalog wins, so a Model
/// is always called what its Provider calls it now.
#[derive(Clone, Debug)]
struct SelectionPresentation {
    outlook: Origin,
    selection: AgentSelection,
    provider_display_name: String,
    model: Option<ModelDescriptor>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ModelPicker {
    outlook: Origin,
    open: bool,
    request_sequence: u64,
    active_request: Option<ModelListRequest>,
    /// What the Model chosen here is for, which the opener decides.
    purpose: ModelPickerPurpose,
    /// The Selection this picker was opened onto, kept because the Selection a
    /// caller passes in later is the Session's own — and a picker opened to
    /// choose a Setting's value must not be dragged onto the Model the reader
    /// happens to be conversing at when the catalog lands.
    opened_on: Option<AgentSelection>,
    /// The latest catalog heard for each Outlook, whether a listing this
    /// picker asked for or one the server pushed. Kept per Outlook so turning
    /// back to one names its Models again without waiting to hear the catalog
    /// anew.
    cached_providers: HashMap<Origin, Vec<ProviderModels>>,
    /// Moves whenever a catalog in the cache changes, including listings and
    /// readings as well as pushes.
    catalog_revisions: HashMap<Origin, u64>,
    /// How many catalogs each Outlook's Server has pushed, which tells a
    /// reading asked of it earlier whether a newer word has landed since.
    pushes: HashMap<Origin, u64>,
    /// The Models on show, which outlive the overlay so a Provider the picker
    /// last listed goes on being named by it.
    list: AgentSelectionList,
    /// One current presentation per Outlook, retained while another Outlook is
    /// visible so returning to it restores the label it previously showed.
    selection_presentations: Vec<SelectionPresentation>,
}

/// How the latest catalog heard for each Outlook names its Providers and
/// Models, read wherever a Session's Agent Selection is named beyond the
/// picker. A name no catalog in hand gives is nothing, for the caller to
/// stand something in for.
#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct CatalogNames<'a>(&'a HashMap<Origin, Vec<ProviderModels>>);

impl<'a> CatalogNames<'a> {
    /// What `outlook`'s catalog lists for `provider`.
    fn listed(&self, outlook: &Origin, provider: &ProviderId) -> Option<&'a ProviderModels> {
        self.0
            .get(outlook)?
            .iter()
            .find(|candidate| &candidate.provider == provider)
    }

    /// Which kind of Provider `outlook`'s catalog says `provider` is.
    pub(in crate::tui) fn kind(
        &self,
        outlook: &Origin,
        provider: &ProviderId,
    ) -> Option<ProviderKind> {
        self.listed(outlook, provider)?.kind
    }

    /// What `outlook`'s catalog calls `provider`.
    pub(in crate::tui) fn provider(
        &self,
        outlook: &Origin,
        provider: &ProviderId,
    ) -> Option<&'a str> {
        self.listed(outlook, provider)
            .map(|candidate| candidate.display_name.as_str())
    }

    /// What `outlook`'s catalog calls `model`: as `provider` offers it where
    /// the Provider is known, and otherwise as the first Provider offering a
    /// Model by that identifier does. A Model no row is listed as is named by
    /// the row resolving to it, as Usage Metrics names an Actual Model.
    pub(in crate::tui) fn model(
        &self,
        outlook: &Origin,
        provider: Option<&ProviderId>,
        model: &ModelId,
    ) -> Option<&'a str> {
        let rows = self
            .0
            .get(outlook)?
            .iter()
            .filter(move |candidate| {
                provider.is_none_or(|provider| &candidate.provider == provider)
            })
            .flat_map(|candidate| &candidate.models);
        crate::protocol::actual_model_row(rows, model)
            .map(|descriptor| descriptor.display_name.as_str())
    }
}

/// How the latest catalog heard from one Outlook's Server stands for each of
/// its Providers, read by a surface reporting Availability beyond the picker.
/// A Provider no catalog in hand names has no status yet.
#[derive(Clone, Copy, Debug)]
pub(in crate::tui) struct CatalogStatuses<'a>(&'a [ProviderModels]);

impl<'a> CatalogStatuses<'a> {
    pub(in crate::tui) fn status(
        &self,
        provider: &ProviderId,
    ) -> Option<&'a ProviderCatalogStatus> {
        self.0
            .iter()
            .find(|candidate| &candidate.provider == provider)
            .map(|candidate| &candidate.status)
    }
}

/// What one part of an Agent Selection's summary names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SelectionPart {
    Provider,
    Model,
    /// One Model Option's chosen value: the reasoning effort, the Context,
    /// the speed, or the routing tier.
    Option,
}

/// One part of an Agent Selection's summary, as it is drawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SelectionReading {
    pub(super) part: SelectionPart,
    pub(super) text: String,
}

impl SelectionReading {
    fn new(part: SelectionPart, text: impl Into<String>) -> Self {
        Self {
            part,
            text: text.into(),
        }
    }
}

impl ModelPicker {
    pub(super) fn cached_model_for_options(
        &self,
        current: Option<&AgentSelection>,
    ) -> Option<ModelDescriptor> {
        if let Some(current) = current {
            return self.cached_model(&current.provider, &current.model);
        }
        let mut defaults = self.cache().iter().filter_map(default_model);
        let model = defaults.next()?;
        defaults.next().is_none().then(|| model.clone())
    }

    pub(super) fn cached_model(
        &self,
        provider: &ProviderId,
        model: &ModelId,
    ) -> Option<ModelDescriptor> {
        self.cache()
            .iter()
            .find(|catalog| &catalog.provider == provider)?
            .models
            .iter()
            .find(|descriptor| &descriptor.id == model)
            .cloned()
    }

    pub(super) fn begin_refresh(&mut self) -> ModelListRequest {
        self.request_sequence = self.request_sequence.wrapping_add(1);
        let request = ModelListRequest::new(self.request_sequence, self.outlook.clone());
        self.active_request = Some(request.clone());
        request
    }

    /// Lists what `origin`'s Server offers, that of whatever is in view.
    pub(super) fn look_at(&mut self, origin: &Origin) {
        if self.outlook == *origin {
            return;
        }
        self.outlook = origin.clone();
        self.close();
        self.active_request = None;
        self.list.clear();
    }

    /// Re-keys the picker's Outlook, active request, and cached catalogs in
    /// one atomic pass when Remotes are renamed, keeping its cached Models and
    /// presentation intact.
    pub(super) fn rename_origins(&mut self, renames: &shaman_client_model::remotes::RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        renames.apply_origin(&mut self.outlook);
        if let Some(active) = &mut self.active_request {
            active.rename_origins(renames);
        }
        renames.rekey_origin_map(&mut self.cached_providers);
        renames.rekey_origin_map(&mut self.catalog_revisions);
        renames.rekey_origin_map(&mut self.pushes);
        for presentation in &mut self.selection_presentations {
            renames.apply_origin(&mut presentation.outlook);
        }
    }

    /// Drops cached catalogs and push markers held for a removed Remote.
    pub(super) fn forget_origin(&mut self, outlook: &Origin) {
        self.cached_providers.remove(outlook);
        self.catalog_revisions.remove(outlook);
        self.pushes.remove(outlook);
    }

    /// The latest catalog heard for the current Outlook, or nothing yet.
    fn cache(&self) -> &[ProviderModels] {
        self.catalog_of(&self.outlook)
    }

    /// The latest catalog heard for `outlook`, or nothing yet.
    pub(super) fn catalog_of(&self, outlook: &Origin) -> &[ProviderModels] {
        self.cached_providers
            .get(outlook)
            .map_or(&[], Vec::as_slice)
    }

    pub(super) fn is_active_request(&self, request: &ModelListRequest) -> bool {
        self.active_request.as_ref() == Some(request)
    }

    pub(super) fn open(
        &mut self,
        current: Option<&AgentSelection>,
        provider_scope: Option<ProviderId>,
        purpose: ModelPickerPurpose,
    ) -> ModelListRequest {
        self.open = true;
        self.purpose = purpose;
        self.opened_on = current.cloned();
        self.list.open(
            self.cache().to_vec(),
            provider_scope,
            current.map(InForce::Model),
        );
        self.begin_refresh()
    }

    pub(super) fn close(&mut self) {
        self.open = false;
        self.purpose = ModelPickerPurpose::default();
        self.opened_on = None;
        self.list.close();
    }

    pub(super) fn purpose(&self) -> ModelPickerPurpose {
        self.purpose
    }

    /// The Selection this picker reads as the one in force — which row it
    /// focuses, and which row it marks as the reader's current choice.
    ///
    /// A picker choosing the Agent takes the Session's own Selection, which is
    /// what its callers hand in. A picker choosing a Setting's value takes the
    /// Selection that Setting was holding when the row opened it instead: the
    /// Session's Model is not what this picker is asking about, and letting it
    /// in would move the focus off the reader's pin the moment a catalog
    /// listing came back.
    pub(super) fn selection_in_force(
        &self,
        current: Option<&AgentSelection>,
    ) -> Option<AgentSelection> {
        match self.purpose {
            ModelPickerPurpose::AgentSelection => current.cloned(),
            ModelPickerPurpose::Setting(_) => self.opened_on.clone(),
        }
    }

    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    pub(super) fn is_loading(&self) -> bool {
        self.active_request.is_some() && self.list.is_empty()
    }

    /// The Agent Selection list on show, and what the reader's keys may do
    /// to it.
    pub(super) fn list(&self) -> &AgentSelectionList {
        &self.list
    }

    pub(super) fn keys(&mut self) -> ListKeys<'_> {
        self.list.keys()
    }

    /// The Provider's name as the user reads it, from whichever catalog the
    /// picker has heard — the live list first, then the cache. A Provider no
    /// catalog has named yet goes by its wire identifier, the only name known.
    pub(super) fn provider_display_name<'a>(&'a self, provider: &'a ProviderId) -> &'a str {
        self.listed_provider(provider)
            .map_or(provider.as_str(), |candidate| &candidate.display_name)
    }

    /// How the latest catalog heard for each Outlook names its Providers and
    /// Models, for a surface naming them outside the picker.
    pub(super) fn catalog_names(&self) -> CatalogNames<'_> {
        CatalogNames(&self.cached_providers)
    }

    pub(super) fn catalog_revision(&self, outlook: &Origin) -> u64 {
        self.catalog_revisions
            .get(outlook)
            .copied()
            .unwrap_or_default()
    }

    fn replace_catalog(&mut self, outlook: Origin, providers: Vec<ProviderModels>) {
        let revision = self.catalog_revisions.entry(outlook.clone()).or_default();
        *revision = revision.wrapping_add(1);
        self.cached_providers.insert(outlook, providers);
    }

    /// How the latest catalog heard for `outlook` stands for each Provider,
    /// for a surface reporting Availability outside the picker.
    pub(super) fn catalog_statuses(&self, outlook: &Origin) -> CatalogStatuses<'_> {
        CatalogStatuses(self.catalog_of(outlook))
    }

    /// A Provider's Models as the picker has them, from the listing on screen while it is open.
    /// Closed, that listing goes stale, and the catalog last pushed is the newer word.
    /// Nothing while no catalog has named it.
    fn listed_provider(&self, provider: &ProviderId) -> Option<&ProviderModels> {
        self.listed_on(&self.outlook, provider)
    }

    /// A Provider's Models as `origin`'s Server last gave them. For the
    /// Outlook the picker looks at, that is [`Self::listed_provider`]'s
    /// answer; any other Origin has only the catalog last heard from it.
    fn listed_on(&self, origin: &Origin, provider: &ProviderId) -> Option<&ProviderModels> {
        let cached = || {
            self.catalog_of(origin)
                .iter()
                .find(|candidate| &candidate.provider == provider)
        };
        if origin != &self.outlook {
            return cached();
        }
        if self.open {
            self.list.provider(provider).or_else(cached)
        } else {
            cached().or_else(|| self.list.provider(provider))
        }
    }

    /// Puts focus back on the Selection in force, which another client
    /// changing it asks for. The window follows focus there as the keys
    /// would carry it.
    pub(super) fn refocus(&mut self, current: Option<&AgentSelection>) {
        if self.open {
            let in_force = self.selection_in_force(current);
            self.list.refocus(in_force.as_ref().map(InForce::Model));
        }
    }

    pub(super) fn load(
        &mut self,
        request: &ModelListRequest,
        catalog: ModelCatalog,
        current: Option<&AgentSelection>,
    ) {
        if self.active_request.as_ref() != Some(request) {
            return;
        }
        let providers = normalize_catalog(catalog.providers);
        self.replace_catalog(request.outlook().clone(), providers.clone());
        if request.outlook() != &self.outlook {
            return;
        }
        let in_force = self.selection_in_force(current);
        self.list
            .load(providers, in_force.as_ref().map(InForce::Model));
    }

    /// Takes in a catalog a server pushed unasked, for the Outlook it serves.
    /// It feeds the cache every summary and Provider name is read from, and
    /// nothing else: the rows of a picker already open keep answering to the
    /// listing it asked for.
    pub(super) fn adopt_catalog(&mut self, outlook: Origin, catalog: ModelCatalog) {
        *self.pushes.entry(outlook.clone()).or_default() += 1;
        self.replace_catalog(outlook, normalize_catalog(catalog.providers));
    }

    /// How many catalogs `outlook`'s Server has pushed so far.
    pub(super) fn pushes(&self, outlook: &Origin) -> u64 {
        self.pushes.get(outlook).copied().unwrap_or_default()
    }

    /// Takes in what a reading of `outlook`'s Server found, asked of it when
    /// it had pushed `pushes` catalogs, into the cache as a push would go —
    /// unless it has pushed one since, which is its newer word.
    pub(super) fn adopt_reading(&mut self, outlook: Origin, catalog: ModelCatalog, pushes: u64) {
        if self.pushes(&outlook) == pushes {
            self.replace_catalog(outlook, normalize_catalog(catalog.providers));
        }
    }

    pub(super) fn finish(&mut self, request: &ModelListRequest) {
        if self.active_request.as_ref() == Some(request) {
            self.active_request = None;
        }
    }

    pub(super) fn fail(&mut self, request: &ModelListRequest, error: String) {
        if self.active_request.as_ref() != Some(request) {
            return;
        }
        if request.outlook() == &self.outlook {
            self.list.fail(&error);
        }
        self.active_request = None;
    }

    pub(super) fn begin_retry(&mut self) -> Option<ModelListRequest> {
        self.list.is_retry_selected().then(|| {
            self.request_sequence = self.request_sequence.wrapping_add(1);
            let request = ModelListRequest::new(self.request_sequence, self.outlook.clone());
            self.active_request = Some(request.clone());
            request
        })
    }

    /// The Models the window shows, drawn in `capacity` lines of a list
    /// `width` columns wide with the Selection in force marked; see
    /// [`AgentSelectionList::draw`].
    pub(super) fn draw_rows(
        &self,
        capacity: usize,
        height: usize,
        width: u16,
        current: Option<&AgentSelection>,
        layout: RowLayout,
        theme: &Theme,
    ) -> AgentSelectionLines<'_> {
        let in_force = self.selection_in_force(current);
        self.list.draw(
            capacity,
            height,
            width,
            in_force.as_ref().map(InForce::Model),
            layout,
            theme,
        )
    }

    /// An Agent Selection on `origin` as the TUI names it, part by part, each
    /// beside what it names: the Provider, the Model, and each Model Option
    /// chosen, as `origin`'s catalog names them.
    pub(super) fn selection_readings_on(
        &self,
        origin: &Origin,
        selection: &AgentSelection,
        detailed: bool,
    ) -> Vec<SelectionReading> {
        let presentation = self.selection_presentations.iter().find(|presentation| {
            presentation.outlook == *origin && presentation.selection == *selection
        });
        // The latest catalog names the Model; the presentation frozen when the
        // selection came into force stands in only while no catalog does.
        let listed = self.listed_on(origin, &selection.provider);
        let provider_display_name = listed
            .map(|provider| provider.display_name.as_str())
            .or_else(|| {
                presentation.map(|presentation| presentation.provider_display_name.as_str())
            })
            .unwrap_or(selection.provider.as_str());
        let model = listed
            .and_then(|provider| {
                provider
                    .models
                    .iter()
                    .find(|model| model.id == selection.model)
            })
            .or_else(|| presentation.and_then(|presentation| presentation.model.as_ref()));
        let provider = SelectionReading::new(SelectionPart::Provider, provider_display_name);
        let Some(model) = model else {
            let model = SelectionReading::new(SelectionPart::Model, selection.model.to_string());
            return if detailed {
                vec![provider, model]
            } else {
                vec![model]
            };
        };
        let model_reading = SelectionReading::new(SelectionPart::Model, model.display_name.clone());
        if !detailed {
            return vec![model_reading];
        }
        let mut parts = vec![provider, model_reading];
        for role in [
            ModelOptionRole::ReasoningEffort,
            ModelOptionRole::Context,
            ModelOptionRole::Speed,
            ModelOptionRole::RoutingTier,
        ] {
            let Some(descriptor) = model.options.iter().find(|option| option.role == role) else {
                continue;
            };
            // Naming no option only the user chooses is naming its default, as their picker shows.
            let selected = selection
                .options
                .iter()
                .find(|selected| selected.id == descriptor.id)
                .cloned()
                .or_else(|| {
                    descriptor
                        .role
                        .is_the_users_alone()
                        .then(|| descriptor.default_selection())
                });
            let Some(selected) = selected else {
                continue;
            };
            let value = match (&descriptor.kind, &selected.value) {
                (ModelOptionKind::Select { choices, .. }, ModelOptionValue::Select { choice }) => {
                    choices
                        .iter()
                        .find(|candidate| candidate.id == *choice)
                        .map_or_else(|| choice.to_string(), |choice| choice.label.clone())
                }
                (ModelOptionKind::Toggle { .. }, ModelOptionValue::Toggle { enabled }) => {
                    if *enabled { "On" } else { "Off" }.to_owned()
                }
                _ => continue,
            };
            parts.push(SelectionReading::new(SelectionPart::Option, value));
        }
        parts
    }

    /// Keeps the best presentation currently available beside the durable
    /// selection on `origin`, as the fallback a summary reads when no catalog
    /// the picker holds names the Model. A missing catalog has an explicit ID
    /// fallback. A real selection change replaces the Origin's presentation,
    /// and an interval with no selection ends it so reselecting the same
    /// Agent can capture metadata learned in the meantime.
    pub(super) fn remember_selection(
        &mut self,
        origin: &Origin,
        selection: Option<&AgentSelection>,
    ) {
        let Some(selection) = selection else {
            self.selection_presentations
                .retain(|presentation| presentation.outlook != *origin);
            return;
        };
        let existing = self
            .selection_presentations
            .iter()
            .position(|presentation| presentation.outlook == *origin);
        if existing.is_some_and(|index| self.selection_presentations[index].selection == *selection)
        {
            return;
        }
        let provider = self.listed_on(origin, &selection.provider);
        let provider_display_name = provider.map_or_else(
            || selection.provider.to_string(),
            |provider| provider.display_name.clone(),
        );
        let model = provider.and_then(|provider| {
            provider
                .models
                .iter()
                .find(|model| model.id == selection.model)
                .cloned()
        });
        let presentation = SelectionPresentation {
            outlook: origin.clone(),
            selection: selection.clone(),
            provider_display_name,
            model,
        };
        if let Some(index) = existing {
            self.selection_presentations[index] = presentation;
        } else {
            self.selection_presentations.push(presentation);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::protocol::{ProviderCapabilities, ProviderModelCatalog};

    use super::*;

    /// Each Origin's catalog says which kind its Providers are, so an ACP
    /// Provider a paired Remote hosts is named by the plug wherever the TUI
    /// names a Session of that Remote's, and by nothing on an Origin whose
    /// catalog does not list it.
    #[test]
    fn a_paired_remotes_acp_provider_is_named_by_the_plug_from_that_remotes_catalog() {
        let studio = Origin::Remote("studio".to_owned());
        let gemini = ProviderId::new("gemini");
        let mut picker = ModelPicker::default();
        picker.adopt_catalog(
            studio.clone(),
            ModelCatalog {
                providers: vec![ProviderModelCatalog {
                    provider: gemini.clone(),
                    display_name: "Gemini".to_owned(),
                    models: Vec::new(),
                    status: ProviderCatalogStatus::Fresh,
                    approval_posture: None,
                    kind: Some(ProviderKind::Acp),
                    capabilities: Some(ProviderCapabilities::default()),
                }],
            },
        );
        let names = picker.catalog_names();
        let glyph = |outlook: &Origin| {
            super::super::provider_icons::provider_icon(&gemini, names.kind(outlook, &gemini))
        };
        assert_eq!(glyph(&studio), Some(shaman_icons::ACP_PROVIDER));
        assert_eq!(glyph(&Origin::Local), None);
    }
}
