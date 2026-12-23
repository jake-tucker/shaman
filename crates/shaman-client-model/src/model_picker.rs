//! The shared Model Picker, Model Catalog cache, Model Options staging,
//! Approval Posture projection, and under-composer Agent Selection reading
//! (ADR-0084, spec E7).
//!
//! Everything that names no cell, key press, or toolkit type lives here so the
//! desktop app's picker view stays thin and model tests run without a window or
//! Server.

use std::collections::HashMap;

use shaman_protocol::{
    AcpPermissions, AgentSelection, ApprovalPosture, ClaudePermissionMode, CodexApprovalPolicy,
    CodexSandboxMode, CopilotPermissions, EffectiveSettings, ModelAvailability, ModelCatalog,
    ModelDescriptor, ModelDetails, ModelId, ModelOptionDescriptor, ModelOptionId, ModelOptionKind,
    ModelOptionRole, ModelOptionSelection, ModelOptionValue, ModelPrice, ModelPriceCategory,
    ModelPriceTier, Origin, ProviderCapabilities, ProviderCatalogStatus, ProviderId, ProviderKind,
    ProviderModelCatalog, ProviderUnavailability, SessionApprovalPosture,
    UpdateApprovalPostureRequest, actual_model_row,
    settings::{SCHEMA, SettingChoice, keys as setting_keys},
};

use crate::{
    matching::fuzzy_matches,
    providers::{floor_capabilities, name_without_catalog},
    remote_access::{KnownAccess, RemoteAccess},
    remotes::RemoteRenames,
    working::model_named,
};

#[cfg(test)]
mod tests;

/// What an ACP Provider's one posture dimension is called.
pub const ACP_PERMISSIONS_LABEL: &str = "Permissions";

/// Words shown when an Approval Posture carries a value this build does not know.
pub const UNKNOWN_POSTURE: &str = "Unknown posture";

/// Line shown beneath the known posture values when the open Session's posture
/// cannot be read by this build.
pub const UNKNOWN_POSTURE_UPDATE_NOTICE: &str =
    "Update Shaman on this machine to read this session's posture.";

/// Words added to the under-composer reading when the Agent Selection changed
/// while a Turn works.
pub const FROM_NEXT_TURN: &str = "from the next turn";

/// Words shown for a posture update on its way to the Provider.
pub const POSTURE_APPLYING: &str = "applying…";

/// Words shown for a posture that takes effect on the next Turn.
pub const POSTURE_NEXT_TURN: &str = "posture from the next turn";

/// Words shown when the Server refused or failed to apply a posture.
pub const POSTURE_NOT_APPLIED: &str = "posture not applied";

/// Words shown while the catalog is loading with nothing cached yet.
pub const LOADING_MODELS: &str = "Loading models…";

/// Words shown when a search query or empty catalog leaves no rows.
pub const NO_MODELS_FOUND: &str = "No models found";

/// Fallback words when no Agent Selection is available yet.
pub const AGENT_UNAVAILABLE: &str = "Agent unavailable";

/// The order an option picker lists a Model's Options in, by role: an ACP
/// Provider's Mode first, as what it does most turns on it, then the rest
/// as every Native Provider has listed them.
pub const OPTION_ROLE_ORDER: [ModelOptionRole; 7] = [
    ModelOptionRole::Mode,
    ModelOptionRole::ReasoningEffort,
    ModelOptionRole::Context,
    ModelOptionRole::Speed,
    ModelOptionRole::RoutingTier,
    ModelOptionRole::Verbosity,
    ModelOptionRole::Other,
];

/// `options` in the order an option picker lists them ([`OPTION_ROLE_ORDER`]),
/// each role's in the order its Model declares them, and any of a role this
/// build does not know last.
pub fn in_picker_order(options: &[ModelOptionDescriptor]) -> Vec<&ModelOptionDescriptor> {
    let rank = |role: ModelOptionRole| {
        OPTION_ROLE_ORDER
            .iter()
            .position(|ordered| *ordered == role)
            .unwrap_or(OPTION_ROLE_ORDER.len())
    };
    let mut ordered = options.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|option| rank(option.role));
    ordered
}

/// Whether the Provider a catalog lists, of `kind`, whose Server gives it
/// `approval_posture`, has an Approval Posture: one its Server
/// gives a posture, or any ACP Provider, every one of which takes Shaman's own
/// (ADR-0093).
fn has_approval_posture(
    kind: Option<ProviderKind>,
    approval_posture: Option<&ApprovalPosture>,
) -> bool {
    approval_posture.is_some() || kind == Some(ProviderKind::Acp)
}

/// Whether the Native Provider `provider` has an Approval Posture in this
/// build's Settings schema.
fn native_provider_has_approval_posture(provider: &ProviderId) -> bool {
    provider.is_native()
        && ApprovalPosture::for_provider(
            provider,
            Some(ProviderKind::Native),
            &EffectiveSettings::default(),
        )
        .is_some()
}

/// One catalog listing request issued by the Model Picker for a specific
/// Origin.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelListRequest {
    sequence: u64,
    origin: Origin,
}

impl ModelListRequest {
    pub fn new(sequence: u64, origin: Origin) -> Self {
        Self { sequence, origin }
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        renames.apply_origin(&mut self.origin);
    }
}

/// Identifies one Model under its Provider.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ModelKey {
    pub provider: ProviderId,
    pub model: ModelId,
}

impl ModelKey {
    pub fn new(provider: ProviderId, model: ModelId) -> Self {
        Self { provider, model }
    }

    pub fn from_model(model: &ModelDescriptor) -> Self {
        Self::new(model.provider.clone(), model.id.clone())
    }

    pub fn from_selection(selection: &AgentSelection) -> Self {
        Self::new(selection.provider.clone(), selection.model.clone())
    }
}

/// A selectable row in the Model Picker's list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelListSelection {
    Model(ModelKey),
    Retry(ProviderId),
}

/// What a Server makes of an Agent Selection, as its catalog says.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelOffer {
    /// Its catalog has not said which Models the Provider has.
    NotKnown,
    /// It has the Model, and offers the selection as this: without the options
    /// the Model does not have there.
    Offered(AgentSelection),
    /// The Provider is not hosted or not enabled there, or lists no such Model.
    NotOffered,
}

impl ModelOffer {
    /// What a Server whose catalog is in hand makes of `selection`, wherever
    /// it was chosen, letting this side do what `access` says: `hosted` is how
    /// the Provider of `selection` stands in that catalog and the Models it
    /// lists, where it hosts it. An option its Model does not have there, or
    /// that this side may not set, is left out and the Model kept.
    pub fn of(
        selection: &AgentSelection,
        hosted: Option<(&ProviderCatalogStatus, &[ModelDescriptor])>,
        access: &RemoteAccess,
    ) -> Self {
        let Some((status, models)) = hosted else {
            return Self::NotOffered;
        };
        if is_disabled(status) {
            return Self::NotOffered;
        }
        if models.is_empty() && still_to_be_listed(status) {
            return Self::NotKnown;
        }
        let Some(model) = models.iter().find(|model| model.id == selection.model) else {
            return Self::NotOffered;
        };
        let mut held = selection.clone();
        held.options.retain(|chosen| {
            model.options.iter().any(|option| {
                option.id == chosen.id && option_value_is_available(option, &chosen.value)
            })
        });
        Self::Offered(access.without_refused_modes(held, model))
    }
}

/// One Provider as a normalized catalog lists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderModels {
    pub provider: ProviderId,
    pub display_name: String,
    pub models: Vec<ModelDescriptor>,
    pub status: ProviderCatalogStatus,
    pub approval_posture: Option<ApprovalPosture>,
    /// Which kind of Provider this is, as its catalog says it.
    pub kind: Option<ProviderKind>,
    /// What this Provider can do, as its runtime declares it; where its
    /// catalog says nothing, [`floor_capabilities`] stands in.
    pub capabilities: Option<ProviderCapabilities>,
}

impl ProviderModels {
    /// Whether this Provider has an Approval Posture, as
    /// [`has_approval_posture`] judges its catalog.
    pub fn has_approval_posture(&self) -> bool {
        has_approval_posture(self.kind, self.approval_posture.as_ref())
    }
}

/// One rendered row in the Model Picker's Provider/Model list.
#[derive(Clone, Copy, Debug)]
pub enum ModelPickerRow<'a> {
    Provider {
        provider: &'a ProviderId,
        name: &'a str,
        /// The glyph naming it, as its catalog says which kind it is.
        glyph: Option<char>,
        refreshing: bool,
    },
    Model {
        model: &'a ModelDescriptor,
        selected: bool,
        current: bool,
        unavailable: bool,
    },
    Error {
        provider: &'a ProviderId,
        name: &'a str,
        message: &'a str,
        selected: bool,
    },
    Unavailable {
        provider: &'a ProviderId,
        name: &'a str,
        reason: ProviderUnavailability,
        message: &'a str,
        fix: &'a str,
        selected: bool,
    },
}

/// What one part of an Agent Selection's summary names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SelectionPart {
    Provider,
    Model,
    Option,
}

/// One part of an Agent Selection's summary, as drawn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionReading {
    pub part: SelectionPart,
    pub text: String,
}

impl SelectionReading {
    fn new(part: SelectionPart, text: impl Into<String>) -> Self {
        Self {
            part,
            text: text.into(),
        }
    }
}

/// How the open Session's Approval Posture application status reads under the
/// composer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PostureStatus {
    Applying,
    NextTurn,
    Failed { can_retry: bool },
}

impl PostureStatus {
    pub const fn text(self) -> &'static str {
        match self {
            Self::Applying => POSTURE_APPLYING,
            Self::NextTurn => POSTURE_NEXT_TURN,
            Self::Failed { .. } => POSTURE_NOT_APPLIED,
        }
    }
}

/// Everything the one reading under the composer's field needs to draw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ComposerAgentReading {
    /// Provider for the leading glyph, when a selection is known.
    pub provider: Option<ProviderId>,
    /// The leading glyph naming `provider`, as its Origin's catalog says
    /// which kind of Provider it is.
    pub provider_glyph: Option<char>,
    /// Provider display name, Model display name, and non-omitted Model Option
    /// labels (or `["Agent unavailable"]` when none is known).
    pub selection_parts: Vec<String>,
    /// True when an Agent Selection change was made while a Turn works.
    pub from_next_turn: bool,
    /// Approval Posture in plain words (or `"Unknown posture"`).
    pub posture_words: Option<String>,
    /// True when the Session's posture carries a value this build does not know.
    pub posture_unknown: bool,
    /// Application state of the open Session's posture, when not quietly Applied.
    pub posture_status: Option<PostureStatus>,
    /// Whether pressing the reading opens the Model Picker.
    pub interactive: bool,
}

/// The posture choice staged inside the open Model Picker (nothing applies
/// until `"Use"`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PendingPosture {
    /// Opened on an unknown posture; the reader has not chosen a known value or
    /// reset to the Setting yet.
    KeepUnknown,
    /// Follow the Provider's Setting (clears any Session override on `"Use"`).
    FollowSetting,
    /// Override the Session's posture with an explicit known value.
    Override(ApprovalPosture),
}

/// One posture value row rendered in the Model Picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostureChoiceRow {
    pub native: &'static str,
    pub words: &'static str,
    pub meaning: &'static str,
    pub value: ApprovalPosture,
    /// True when this row is explicitly pinned as an override (drawn with fill).
    pub overridden: bool,
    /// True when the Provider's Setting gives this value (drawn with tick).
    pub from_setting: bool,
    /// Why it may not be chosen there, where it may not: said beside the row,
    /// which stands disabled.
    pub why_not_allowed: Option<String>,
}

/// The last row of a posture section, which follows the Provider's Setting.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FollowSettingRow {
    pub label: String,
    pub setting_words: Option<String>,
    pub active: bool,
    /// Why the Setting may not be followed there, where what it gives may not
    /// be chosen either.
    pub why_not_allowed: Option<String>,
}

/// One posture dimension (e.g. Claude's Permission mode, or Codex's Approval
/// policy / Sandbox).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostureDimensionGroup {
    pub label: &'static str,
    pub rows: Vec<PostureChoiceRow>,
    pub follow_setting: Option<FollowSettingRow>,
}

/// The complete Approval Posture section projected for the open Model Picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PostureSection {
    pub groups: Vec<PostureDimensionGroup>,
    pub unknown_notice: Option<&'static str>,
}

/// One choice inside a Model Option row in the Model Picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionChoiceView {
    pub value: ModelOptionValue,
    pub label: String,
    pub description: Option<String>,
    pub selected: bool,
    pub available: bool,
}

/// One Model Option row in the Model Picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionRowView {
    pub id: ModelOptionId,
    pub label: String,
    pub description: Option<String>,
    pub choices: Vec<OptionChoiceView>,
    /// Why it may not be chosen there, where it may not: none of its choices
    /// is then available.
    pub why_not_allowed: Option<String>,
}

/// How pressing `"Use"` on the Landing changes that Origin's one-Session
/// Approval Posture override.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LandingPostureChange {
    /// Pin this posture as the Landing's one-Session override.
    Override(ApprovalPosture),
    /// Clear any Landing override and follow the Provider's Setting again.
    FollowSetting,
}

impl LandingPostureChange {
    /// Converts this change into the Landing override value (`Some` to pin,
    /// `None` to follow the Setting).
    pub fn into_override(self) -> Option<ApprovalPosture> {
        match self {
            Self::Override(posture) => Some(posture),
            Self::FollowSetting => None,
        }
    }
}

/// What pressing `"Use"` in the Model Picker produces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModelPickerApplied {
    pub selection: Option<AgentSelection>,
    /// Open Session Approval Posture update, when opened in an open Session.
    pub posture: Option<UpdateApprovalPostureRequest>,
    /// Landing Approval Posture override update, when opened on the Landing
    /// (`None` means unchanged).
    pub landing_posture: Option<LandingPostureChange>,
}

/// Result of cycling the Approval Posture (`⌘G` / `Ctrl+G`) on the Landing or
/// in an open Session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PostureCycle {
    /// Pin this posture as the Landing's one-Session override.
    Landing(ApprovalPosture),
    /// Ask `session`'s Server to apply `request` as its Approval Posture.
    Session {
        session: shaman_protocol::SessionReference,
        request: UpdateApprovalPostureRequest,
    },
    /// Posture cycling cannot act right now, with the one-sentence reason shown
    /// on the composer line, dimmed Command Palette row, and macOS menu bar.
    Unavailable(String),
}

/// Result of advancing a Model's unique Reasoning Effort option (`⌘T` / `Ctrl+T`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReasoningCycle {
    Advanced(AgentSelection),
    Unavailable(String),
}

/// A formatted token price table for a Model's details pane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriceTable {
    pub heading: String,
    pub tier_headers: Vec<String>,
    pub rows: Vec<PriceTableRow>,
}

/// One row of a formatted token price table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriceTableRow {
    pub label: &'static str,
    pub cells: Vec<String>,
}

#[derive(Clone, Debug)]
struct SelectionPresentation {
    origin: Origin,
    selection: AgentSelection,
    provider_display_name: String,
    model: Option<ModelDescriptor>,
}

/// What surface opened the Model Picker: an open Session, the Landing, or an
/// `AgentSelection` Setting (such as `derivation.errand`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ModelPickerPurpose {
    Session,
    #[default]
    Landing,
    Setting,
}

impl ModelPickerPurpose {
    /// Whether this purpose strips user-only Model Options (such as Routing Tiers
    /// and ACP modes, per ADRs 0070/0093).
    const fn strips_user_only_options(self) -> bool {
        matches!(self, Self::Setting)
    }

    /// Whether this purpose omits default option values so only explicit
    /// non-default overrides are retained.
    const fn omits_default_options(self) -> bool {
        matches!(self, Self::Setting)
    }

    /// Whether this purpose hides Approval Posture completely.
    const fn hides_posture(self) -> bool {
        matches!(self, Self::Setting)
    }
}

/// Shared Model Picker state, per-Origin catalog cache, and staged edits.
#[derive(Clone, Debug, Default)]
pub struct ModelPicker {
    origin: Origin,
    open: bool,
    purpose: ModelPickerPurpose,
    request_sequence: u64,
    active_request: Option<ModelListRequest>,
    cached_providers: HashMap<Origin, Vec<ProviderModels>>,
    /// How many catalogs each Server's has replaced.
    catalog_revisions: HashMap<Origin, u64>,
    /// Why the catalog of each Server could not be read, where it was asked for
    /// and has not been heard since.
    unread: HashMap<Origin, String>,
    catalog_revision: u64,
    providers: Vec<ProviderModels>,
    provider_scope: Option<ProviderId>,
    query: String,
    selected: Option<ModelListSelection>,
    cursor_moved: bool,
    opened_selection: Option<AgentSelection>,
    opened_posture: Option<SessionApprovalPosture>,
    opened_landing_posture: Option<ApprovalPosture>,
    /// Staged option selections per `(ProviderId, ModelId)` while the picker is
    /// open so browsing between Models keeps edited options until closed.
    staged_options: HashMap<ModelKey, AgentSelection>,
    /// Staged Approval Posture per Provider while the picker is open so
    /// switching between Providers on the Landing remembers what was picked
    /// for each Provider without carrying anything across on `"Use"`.
    staged_postures: HashMap<ProviderId, PendingPosture>,
    selection_presentations: Vec<SelectionPresentation>,
    /// What each Remote lets this side do there.
    access: KnownAccess,
}

impl ModelPicker {
    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn catalog_revision(&self) -> u64 {
        self.catalog_revision
    }

    /// Cached Providers and Models last heard for `origin`, or empty if none
    /// has arrived yet.
    pub fn catalog_for(&self, origin: &Origin) -> &[ProviderModels] {
        self.cached_providers
            .get(origin)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Last heard availability status for `provider` on `origin`, if
    /// catalogued.
    pub fn status_for(
        &self,
        origin: &Origin,
        provider: &ProviderId,
    ) -> Option<&ProviderCatalogStatus> {
        self.catalog_for(origin)
            .iter()
            .find(|entry| &entry.provider == provider)
            .map(|entry| &entry.status)
    }

    pub fn is_loading(&self) -> bool {
        self.active_request.is_some() && self.providers.is_empty()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn provider_scope(&self) -> Option<&ProviderId> {
        self.provider_scope.as_ref()
    }

    pub fn purpose(&self) -> ModelPickerPurpose {
        self.purpose
    }

    pub fn in_open_session(&self) -> bool {
        self.purpose == ModelPickerPurpose::Session
    }

    /// The Origin the Model Picker currently browses and refreshes:
    /// `Origin::Local` while open in Setting mode (Settings always belong to
    /// the local Server even while the Landing stands on a Remote), and
    /// otherwise the Server in view.
    pub fn active_origin(&self) -> &Origin {
        if self.open && self.purpose == ModelPickerPurpose::Setting {
            &Origin::Local
        } else {
            &self.origin
        }
    }

    pub fn is_active_request(&self, request: &ModelListRequest) -> bool {
        self.active_request.as_ref() == Some(request)
    }

    /// Reads `origin`'s catalog from now on, the picker closing where it
    /// listed another Server's for whoever was in view. One open for a Setting
    /// lists this machine's whatever is in view, and stands.
    pub(crate) fn look_at(&mut self, origin: Origin) {
        if self.origin == origin {
            return;
        }
        self.origin = origin;
        if self.open && self.purpose == ModelPickerPurpose::Setting {
            return;
        }
        self.close();
        self.active_request = None;
        self.providers.clear();
        self.provider_scope = None;
    }

    pub fn rename_origins(&mut self, renames: &RemoteRenames) {
        if renames.is_empty() {
            return;
        }
        renames.apply_origin(&mut self.origin);
        if let Some(active) = &mut self.active_request {
            active.rename_origins(renames);
        }
        renames.rekey_origin_map(&mut self.cached_providers);
        renames.rekey_origin_map(&mut self.catalog_revisions);
        renames.rekey_origin_map(&mut self.unread);
        for presentation in &mut self.selection_presentations {
            renames.apply_origin(&mut presentation.origin);
        }
    }

    /// Takes what each Remote lets this side do there, which holds what may be
    /// chosen on it to the Posture Ceiling.
    pub(crate) fn know_access(&mut self, access: KnownAccess) {
        self.access = access;
    }

    /// Why `posture` may not be chosen on the Server the picker looks at.
    fn why_posture_not_allowed(&self, posture: &ApprovalPosture) -> Option<String> {
        self.access
            .on(self.active_origin())
            .why_posture_not_allowed(posture)
    }

    /// Why `option` may not be chosen on the Server the picker looks at: a
    /// mode, whose every value may relax what a Provider asks for.
    pub fn why_option_not_allowed(&self, option: &ModelOptionDescriptor) -> Option<String> {
        self.access
            .on(self.active_origin())
            .why_option_not_allowed(option)
    }

    pub fn forget_origin(&mut self, origin: &Origin) {
        self.cached_providers.remove(origin);
        self.unread.remove(origin);
        self.selection_presentations
            .retain(|presentation| &presentation.origin != origin);
    }

    /// Another catalog of `origin`'s Server is held.
    fn note_read(&mut self, origin: &Origin) {
        *self.catalog_revisions.entry(origin.clone()).or_default() += 1;
        self.unread.remove(origin);
    }

    /// The catalog of `origin`'s Server could not be read, for `error`.
    pub fn note_unread(&mut self, origin: Origin, error: String) {
        self.unread.insert(origin, error);
    }

    /// Which of `origin`'s catalogs is held.
    pub(crate) fn catalog_revision_of(&self, origin: &Origin) -> u64 {
        self.catalog_revisions
            .get(origin)
            .copied()
            .unwrap_or_default()
    }

    /// Takes in a catalog pushed unasked by `origin`'s Server.
    pub fn adopt_catalog(&mut self, origin: Origin, catalog: ModelCatalog) {
        self.note_read(&origin);
        let providers = normalize_catalog(catalog.providers);
        let sync_open = self.open && origin == *self.active_origin();
        if sync_open {
            if self.providers.is_empty() {
                self.providers = providers.clone();
            } else {
                merge_providers(&mut self.providers, providers.clone());
            }
        }
        self.cached_providers.insert(origin, providers);
        self.catalog_revision = self.catalog_revision.wrapping_add(1);
        if sync_open {
            let target = self.opened_selection.clone();
            self.focus(target.as_ref(), self.cursor_moved);
            self.ensure_staged_for_focused();
        }
    }

    /// Opens the Model Picker over the cached catalog of the Origin it looks
    /// at, staging `current_selection` and `session_posture` without applying
    /// anything until `"Use"`, and returns a listing request to refresh the
    /// catalog.
    pub fn open(
        &mut self,
        current_selection: Option<&AgentSelection>,
        provider_scope: Option<ProviderId>,
        session_posture: Option<SessionApprovalPosture>,
        in_open_session: bool,
    ) -> ModelListRequest {
        if !in_open_session {
            return self.open_landing(current_selection, None);
        }
        self.open_internal(
            current_selection,
            provider_scope,
            session_posture,
            None,
            ModelPickerPurpose::Session,
        )
    }

    /// Opens the Model Picker on the Landing, over its Origin's cached catalog,
    /// staging `current_selection` and that Origin's one-Session
    /// `landing_posture` override (if any) without applying anything until
    /// `"Use"`, and returns a listing request to refresh the catalog.
    pub fn open_landing(
        &mut self,
        current_selection: Option<&AgentSelection>,
        landing_posture: Option<ApprovalPosture>,
    ) -> ModelListRequest {
        self.open_internal(
            current_selection,
            None,
            None,
            landing_posture,
            ModelPickerPurpose::Landing,
        )
    }

    /// Opens the Model Picker in Setting mode for an `AgentSelection` Setting
    /// (such as `derivation.errand`), pre-focused on `current` if any. Always
    /// browses and refreshes `Origin::Local` without changing the Origin it
    /// looks at otherwise, strips user-only Model Options, retains only explicit
    /// non-default option overrides, and hides Approval Posture.
    pub fn open_setting(&mut self, current: Option<&AgentSelection>) -> ModelListRequest {
        self.open_internal(current, None, None, None, ModelPickerPurpose::Setting)
    }

    fn open_internal(
        &mut self,
        current_selection: Option<&AgentSelection>,
        provider_scope: Option<ProviderId>,
        session_posture: Option<SessionApprovalPosture>,
        landing_posture: Option<ApprovalPosture>,
        purpose: ModelPickerPurpose,
    ) -> ModelListRequest {
        self.open = true;
        self.purpose = purpose;
        self.query.clear();
        self.provider_scope = provider_scope;
        self.providers = self.cache().to_vec();
        self.cursor_moved = false;
        self.opened_selection = current_selection.cloned();
        self.opened_posture.clone_from(&session_posture);
        self.opened_landing_posture.clone_from(&landing_posture);
        self.staged_options.clear();
        self.staged_postures.clear();
        match purpose {
            ModelPickerPurpose::Session => {
                if let Some(posture) = session_posture {
                    let staged = if !posture.value.is_known() {
                        PendingPosture::KeepUnknown
                    } else if posture.pinned {
                        PendingPosture::Override(posture.value.clone())
                    } else {
                        PendingPosture::FollowSetting
                    };
                    let provider = self
                        .provider_scope
                        .clone()
                        .or_else(|| current_selection.map(|sel| sel.provider.clone()))
                        .unwrap_or_else(|| posture.value.provider());
                    self.staged_postures.insert(provider, staged);
                }
            }
            ModelPickerPurpose::Landing => {
                if let Some(posture) = landing_posture {
                    let staged = if posture.is_known() {
                        PendingPosture::Override(posture.clone())
                    } else {
                        PendingPosture::KeepUnknown
                    };
                    let provider = if posture.is_known() {
                        posture.provider()
                    } else {
                        current_selection
                            .map(|sel| sel.provider.clone())
                            .unwrap_or_else(|| posture.provider())
                    };
                    self.staged_postures.insert(provider, staged);
                }
            }
            ModelPickerPurpose::Setting => {}
        }
        self.focus(current_selection, false);
        self.ensure_staged_for_focused();
        self.begin_refresh()
    }

    /// Closes the Model Picker, discarding all staged edits with nothing applied.
    pub fn close(&mut self) {
        if self.active_origin() != &self.origin {
            self.providers.clear();
        }
        self.open = false;
        self.purpose = ModelPickerPurpose::default();
        self.query.clear();
        self.selected = None;
        self.cursor_moved = false;
        self.opened_selection = None;
        self.opened_posture = None;
        self.opened_landing_posture = None;
        self.staged_options.clear();
        self.staged_postures.clear();
    }

    /// Begins a catalog refresh request for the Origin the picker browses
    /// (`Origin::Local` while open in Setting mode, otherwise that of the
    /// Server in view).
    pub fn begin_refresh(&mut self) -> ModelListRequest {
        self.request_sequence = self.request_sequence.wrapping_add(1);
        let request = ModelListRequest::new(self.request_sequence, self.active_origin().clone());
        self.active_request = Some(request.clone());
        request
    }

    /// Retries catalog loading for the Origin the picker browses (e.g., from a
    /// Retry row or unavailable Provider row).
    pub fn begin_retry(&mut self) -> ModelListRequest {
        self.begin_refresh()
    }

    /// Takes in a catalog response (`list_models` or `refresh_models`).
    pub fn load(
        &mut self,
        request: &ModelListRequest,
        catalog: ModelCatalog,
        current: Option<&AgentSelection>,
    ) {
        if self.active_request.as_ref() != Some(request) {
            return;
        }
        self.note_read(request.origin());
        let providers = normalize_catalog(catalog.providers);
        self.cached_providers
            .insert(request.origin().clone(), providers.clone());
        self.catalog_revision = self.catalog_revision.wrapping_add(1);
        if request.origin() != self.active_origin() {
            return;
        }
        if self.providers.is_empty() {
            self.providers = providers;
        } else {
            merge_providers(&mut self.providers, providers);
        }
        if let Some(scope) = self.provider_scope.as_ref()
            && !self
                .providers
                .iter()
                .any(|provider| provider.provider == *scope)
        {
            self.providers.push(ProviderModels {
                display_name: scope.to_string(),
                provider: scope.clone(),
                models: Vec::new(),
                status: ProviderCatalogStatus::Failed {
                    message: "Provider catalog is unavailable".to_owned(),
                },
                approval_posture: None,
                kind: None,
                capabilities: None,
            });
        }
        let target = if self.purpose == ModelPickerPurpose::Setting {
            self.opened_selection.clone()
        } else {
            current.cloned().or_else(|| self.opened_selection.clone())
        };
        self.focus(target.as_ref(), self.cursor_moved);
        self.ensure_staged_for_focused();
    }

    /// Marks `request` finished (after `refresh_models` settles).
    pub fn finish(&mut self, request: &ModelListRequest) {
        if self.active_request.as_ref() == Some(request) {
            self.active_request = None;
        }
    }

    /// Marks `request` failed with `error`, matching the TUI's `failed_listing`.
    pub fn fail(&mut self, request: &ModelListRequest, error: &str) {
        if self.active_request.as_ref() != Some(request) {
            return;
        }
        if request.origin() == self.active_origin() {
            let providers = std::mem::take(&mut self.providers);
            self.providers = failed_listing(providers, self.provider_scope.as_ref(), error);
            self.focus(None, true);
        }
        self.active_request = None;
        self.note_unread(request.origin().clone(), error.to_owned());
    }

    /// Sets the search query and focuses the first visible selectable row.
    pub fn set_query(&mut self, query: &str) {
        if self.query == query {
            return;
        }
        self.query = query.to_owned();
        self.selected = self.selectable().first().cloned();
        self.cursor_moved = false;
        self.ensure_staged_for_focused();
    }

    /// Moves the highlighted row in the Models list by `distance` (wrapping).
    pub fn move_selection(&mut self, distance: isize) {
        let visible = self.selectable();
        if visible.is_empty() {
            self.selected = None;
            return;
        }
        let current = self
            .selected
            .as_ref()
            .and_then(|selected| visible.iter().position(|candidate| candidate == selected))
            .unwrap_or(0);
        let next = (current as isize + distance).rem_euclid(visible.len() as isize) as usize;
        self.selected = Some(visible[next].clone());
        self.cursor_moved = true;
        self.ensure_staged_for_focused();
    }

    /// Directly selects an available Model in the list (pointer press on a row),
    /// staging it without applying until `"Use"`. Unavailable Models (including
    /// Models under an unavailable Provider) take no press.
    pub fn select_model(&mut self, provider: &ProviderId, model: &ModelId) -> bool {
        let key = ModelKey::new(provider.clone(), model.clone());
        let Some((provider_unavailable, descriptor)) = self.listed_model_with_status(&key) else {
            return false;
        };
        if provider_unavailable || descriptor.availability != ModelAvailability::Available {
            return false;
        }
        self.selected = Some(ModelListSelection::Model(key));
        self.cursor_moved = true;
        self.ensure_staged_for_focused();
        true
    }

    /// Whether the currently highlighted row is a Retry row.
    pub fn is_retry_selected(&self) -> bool {
        matches!(self.selected, Some(ModelListSelection::Retry(_)))
    }

    /// The currently highlighted Model in the list (whether available or not,
    /// so the details pane still shows its catalog entry if highlighted by keys).
    pub fn focused_model(&self) -> Option<&ModelDescriptor> {
        let Some(ModelListSelection::Model(key)) = self.selected.as_ref() else {
            return None;
        };
        self.listed_model(key)
    }

    /// Every row the left list renders under the current search query.
    pub fn rows(&self, current: Option<&AgentSelection>) -> Vec<ModelPickerRow<'_>> {
        let current_key = match self.purpose {
            ModelPickerPurpose::Setting => self.opened_selection.as_ref(),
            ModelPickerPurpose::Session | ModelPickerPurpose::Landing => {
                current.or(self.opened_selection.as_ref())
            }
        }
        .map(ModelKey::from_selection);
        let mut rows = Vec::new();
        for provider in &self.providers {
            if !self.is_listed(provider) {
                continue;
            }
            let models = provider
                .models
                .iter()
                .filter(|model| model_matches(&self.query, model))
                .collect::<Vec<_>>();
            let condition = provider_condition(&provider.status);
            if models.is_empty() && condition.is_none() {
                continue;
            }
            rows.push(ModelPickerRow::Provider {
                provider: &provider.provider,
                name: &provider.display_name,
                glyph: shaman_icons::provider_glyph_for(&provider.provider, provider.kind),
                refreshing: matches!(provider.status, ProviderCatalogStatus::Refreshing),
            });
            let provider_unavailable = is_unavailable(&provider.status);
            for model in models {
                let key = ModelKey::from_model(model);
                rows.push(ModelPickerRow::Model {
                    model,
                    selected: self.selected.as_ref()
                        == Some(&ModelListSelection::Model(key.clone())),
                    current: current_key.as_ref() == Some(&key),
                    unavailable: provider_unavailable
                        || model.availability != ModelAvailability::Available,
                });
            }
            if let Some(condition) = condition {
                let selected = self.selected.as_ref()
                    == Some(&ModelListSelection::Retry(provider.provider.clone()));
                rows.push(match condition {
                    ProviderCondition::Failing(message) => ModelPickerRow::Error {
                        provider: &provider.provider,
                        name: &provider.display_name,
                        message,
                        selected,
                    },
                    ProviderCondition::Unavailable {
                        reason,
                        message,
                        fix,
                    } => ModelPickerRow::Unavailable {
                        provider: &provider.provider,
                        name: &provider.display_name,
                        reason,
                        message,
                        fix,
                        selected,
                    },
                });
            }
        }
        rows
    }

    pub fn has_rows(&self) -> bool {
        !self.selectable().is_empty()
    }

    /// The staged `AgentSelection` for the focused Model, if a Model is focused.
    pub fn staged_selection(&self) -> Option<&AgentSelection> {
        let Some(ModelListSelection::Model(key)) = self.selected.as_ref() else {
            return None;
        };
        self.staged_options.get(key)
    }

    /// The Model Options rows for the focused Model, reflecting staged edits.
    pub fn option_rows(&self) -> Vec<OptionRowView> {
        let Some(model) = self.focused_model() else {
            return Vec::new();
        };
        let model = offered_model(model, self.purpose);
        let key = ModelKey::from_model(&model);
        let fallback;
        let staged = match self.staged_options.get(&key) {
            Some(selection) => selection,
            None => {
                fallback = stage_selection(&model, self.opened_selection.as_ref(), self.purpose);
                &fallback
            }
        };
        in_picker_order(&model.options)
            .into_iter()
            .filter_map(|descriptor| {
                let active = shown_option_value(staged, descriptor);
                let mut choices = match &descriptor.kind {
                    ModelOptionKind::Select { choices, .. } => {
                        let mut out: Vec<OptionChoiceView> = choices
                            .iter()
                            .map(|choice| {
                                let value = ModelOptionValue::Select {
                                    choice: choice.id.clone(),
                                };
                                OptionChoiceView {
                                    selected: active.as_ref() == Some(&value),
                                    value,
                                    label: choice.label.clone(),
                                    description: choice.description.clone(),
                                    available: choice.availability == ModelAvailability::Available,
                                }
                            })
                            .collect();
                        if let Some(ModelOptionValue::Select { choice }) = &active
                            && !choices.iter().any(|candidate| &candidate.id == choice)
                        {
                            out.push(OptionChoiceView {
                                value: ModelOptionValue::Select {
                                    choice: choice.clone(),
                                },
                                label: format!("{choice} (unavailable)"),
                                description: None,
                                selected: true,
                                available: false,
                            });
                        }
                        if out.is_empty() {
                            return None;
                        }
                        out
                    }
                    ModelOptionKind::Toggle { .. } => vec![
                        OptionChoiceView {
                            value: ModelOptionValue::Toggle { enabled: false },
                            label: "Off".to_owned(),
                            description: None,
                            selected: active == Some(ModelOptionValue::Toggle { enabled: false }),
                            available: true,
                        },
                        OptionChoiceView {
                            value: ModelOptionValue::Toggle { enabled: true },
                            label: "On".to_owned(),
                            description: None,
                            selected: active == Some(ModelOptionValue::Toggle { enabled: true }),
                            available: true,
                        },
                    ],
                    ModelOptionKind::Unknown => return None,
                };
                let why_not_allowed = self.why_option_not_allowed(descriptor);
                for choice in &mut choices {
                    choice.available &= why_not_allowed.is_none();
                }
                Some(OptionRowView {
                    id: descriptor.id.clone(),
                    label: descriptor.label.clone(),
                    description: descriptor.description.clone(),
                    choices,
                    why_not_allowed,
                })
            })
            .collect()
    }

    /// Sets one Model Option on the focused Model's staged selection.
    pub fn set_option_value(&mut self, option_id: &ModelOptionId, value: ModelOptionValue) -> bool {
        let Some(model) = self.focused_model() else {
            return false;
        };
        let model = offered_model(model, self.purpose);
        let Some(descriptor) = model.options.iter().find(|opt| &opt.id == option_id) else {
            return false;
        };
        if !option_value_is_available(descriptor, &value)
            || self.why_option_not_allowed(descriptor).is_some()
        {
            return false;
        }
        let key = ModelKey::from_model(&model);
        let opened = self.opened_selection.clone();
        let purpose = self.purpose;
        let staged = self
            .staged_options
            .entry(key)
            .or_insert_with(|| stage_selection(&model, opened.as_ref(), purpose));
        apply_option_value(staged, descriptor, value, purpose);
        true
    }

    /// Steps the `option_index`th option row of the focused Model by `delta`
    /// (`-1` or `+1`), skipping unavailable choices.
    pub fn step_option(&mut self, option_index: usize, delta: isize) -> bool {
        let rows = self.option_rows();
        let Some(row) = rows.get(option_index) else {
            return false;
        };
        let available: Vec<&OptionChoiceView> = row
            .choices
            .iter()
            .filter(|choice| choice.available)
            .collect();
        if available.len() < 2 {
            return false;
        }
        let current = available
            .iter()
            .position(|choice| choice.selected)
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(available.len() as isize) as usize;
        let value = available[next].value.clone();
        self.set_option_value(&row.id, value)
    }

    /// The Approval Posture section for the open Model Picker.
    pub fn posture_section(&self, settings: &EffectiveSettings) -> Option<PostureSection> {
        if self.purpose.hides_posture() {
            return None;
        }
        let provider = self.active_posture_provider()?;
        let provider_name = self.provider_display_name(&provider).to_owned();
        let session_unknown = if self.purpose == ModelPickerPurpose::Session {
            self.opened_posture
                .as_ref()
                .is_some_and(|posture| !posture.value.is_known())
        } else {
            self.opened_landing_posture
                .as_ref()
                .is_some_and(|posture| !posture.is_known())
        };
        let setting_posture = self.effective_setting_posture(&provider, settings);
        let setting_words_fallback = if setting_posture.is_none() {
            if self
                .catalog_setting_posture(self.active_origin(), &provider)
                .is_some_and(|posture| !posture.is_known())
            {
                Some(UNKNOWN_POSTURE.to_owned())
            } else {
                None
            }
        } else {
            None
        };
        let staged = self
            .staged_postures
            .get(&provider)
            .cloned()
            .unwrap_or(if session_unknown {
                PendingPosture::KeepUnknown
            } else {
                PendingPosture::FollowSetting
            });
        let marks = PostureMarks {
            staged: &staged,
            hidden: session_unknown && staged == PendingPosture::KeepUnknown,
        };
        let follow = marks.follow_row(
            format!("Follow {provider_name} setting"),
            setting_posture
                .as_ref()
                .filter(|posture| posture.is_known())
                .map(posture_plain_words)
                .or(setting_words_fallback),
        );
        let mut groups = self
            .posture_shape(&provider)
            .map(|shape| posture_groups(&shape, setting_posture.as_ref(), follow, marks))
            .unwrap_or_default();
        self.hold_to_ceiling(&mut groups, &provider);
        if groups.is_empty() && !session_unknown {
            return None;
        }
        Some(PostureSection {
            groups,
            unknown_notice: session_unknown.then_some(UNKNOWN_POSTURE_UPDATE_NOTICE),
        })
    }

    /// Says on each row of `groups`, of `provider`'s posture, why it may not be
    /// chosen, where it may not. A row of one of Codex's two dimensions that the other alone keeps past
    /// the Posture Ceiling brings that other down with it, so neither holds the
    /// other there.
    fn hold_to_ceiling(&self, groups: &mut [PostureDimensionGroup], provider: &ProviderId) {
        let access = self.access.on(self.active_origin());
        for (dimension, group) in groups.iter_mut().enumerate() {
            for row in &mut group.rows {
                match posture_held_to(access, &row.value, dimension) {
                    Ok(value) => row.value = value,
                    Err(why) => row.why_not_allowed = Some(why),
                }
            }
            if let Some(follow) = &mut group.follow_setting {
                follow.why_not_allowed = self.why_setting_not_allowed(provider);
            }
        }
    }

    /// Stages an explicit posture override for `posture`'s Provider without
    /// applying it yet, where it may be chosen.
    pub fn choose_posture_override(&mut self, posture: ApprovalPosture) -> bool {
        if self.purpose.hides_posture()
            || !posture.is_known()
            || self.why_posture_not_allowed(&posture).is_some()
        {
            return false;
        }
        let provider = posture.provider();
        self.staged_postures
            .insert(provider, PendingPosture::Override(posture));
        true
    }

    /// Stages following the active Provider's Setting (resetting any override
    /// for that Provider) without applying it yet.
    pub fn choose_posture_follow_setting(&mut self) -> bool {
        if self.purpose.hides_posture() {
            return false;
        }
        let Some(provider) = self.active_posture_provider() else {
            return false;
        };
        if self.why_setting_not_allowed(&provider).is_some() {
            return false;
        }
        self.staged_postures
            .insert(provider, PendingPosture::FollowSetting);
        true
    }

    /// Why what `provider`'s Setting gives may not be followed on the Remote
    /// the picker looks at.
    fn why_setting_not_allowed(&self, provider: &ProviderId) -> Option<String> {
        self.access
            .on(self.active_origin())
            .why_setting_not_allowed(
                self.told_setting_posture(
                    self.active_origin(),
                    provider,
                    self.opened_posture.as_ref(),
                )
                .as_ref(),
            )
    }

    /// What the Setting of `origin`'s Server gives `provider`, as that Server
    /// tells it, where it tells one this build knows; `held` is what the open
    /// Session runs under.
    pub(crate) fn told_setting_posture(
        &self,
        origin: &Origin,
        provider: &ProviderId,
        held: Option<&SessionApprovalPosture>,
    ) -> Option<ApprovalPosture> {
        let told = |posture: &&ApprovalPosture| posture.is_known() && posture.governs(provider);
        // The catalog carries the target Server's Setting posture for each
        // Provider (including Remotes whose Settings differ from this machine's,
        // even when the open Session has a pinned override).
        self.listed_on(origin, provider)
            .and_then(|catalog| catalog.approval_posture.as_ref())
            .filter(told)
            .or_else(|| {
                // Fallback for older Remotes that do not send `approval_posture`
                // on the catalog: when an open Session follows the Setting (not
                // pinned) and its posture is known, that Session's own value is
                // authoritative.
                held.filter(|held| !held.pinned)
                    .map(|held| &held.value)
                    .filter(told)
            })
            .cloned()
    }

    /// Steps posture dimension `group_index` by `delta` (`-1` or `+1`) using
    /// arrow keys while that posture group holds Tab focus.
    pub fn step_posture(
        &mut self,
        group_index: usize,
        delta: isize,
        settings: &EffectiveSettings,
    ) -> bool {
        let Some(section) = self.posture_section(settings) else {
            return false;
        };
        let Some(group) = section.groups.get(group_index) else {
            return false;
        };
        let total = group.rows.len() + usize::from(group.follow_setting.is_some());
        if total == 0 {
            return false;
        }
        let current = group
            .rows
            .iter()
            .position(|row| row.overridden)
            .or_else(|| {
                group
                    .follow_setting
                    .as_ref()
                    .filter(|follow| follow.active)
                    .map(|_| group.rows.len())
            })
            .or_else(|| {
                group
                    .follow_setting
                    .is_none()
                    .then(|| group.rows.iter().position(|row| row.from_setting))
                    .flatten()
            });
        let allowed = |index: usize| match group.rows.get(index) {
            Some(row) => row.why_not_allowed.is_none(),
            None => group
                .follow_setting
                .as_ref()
                .is_some_and(|follow| follow.why_not_allowed.is_none()),
        };
        let step = |from: usize| (from as isize + delta).rem_euclid(total as isize) as usize;
        let first = match current {
            Some(index) => step(index),
            None if delta < 0 => total - 1,
            None => 0,
        };
        // Past the rows that may not be chosen, to the next that may.
        let Some(next) = std::iter::successors(Some(first), |index| Some(step(*index)))
            .take(total)
            .find(|index| allowed(*index))
        else {
            return false;
        };
        if next < group.rows.len() {
            self.choose_posture_override(group.rows[next].value.clone())
        } else {
            self.choose_posture_follow_setting()
        }
    }

    /// Whether `"Use"` is currently enabled: either a valid, available Model is
    /// focused and its staged options materialize cleanly, or (outside Setting
    /// mode) a staged Approval Posture change can be committed on its own.
    pub fn can_apply(&self) -> bool {
        match self.purpose {
            ModelPickerPurpose::Setting => self.can_apply_focused_model(),
            ModelPickerPurpose::Session => {
                self.can_apply_focused_model() || self.pending_posture_request().is_some()
            }
            ModelPickerPurpose::Landing => {
                self.can_apply_focused_model() || self.pending_landing_posture().is_some()
            }
        }
    }

    /// Commits staged edits on `"Use"`, closing the picker and returning what
    /// changed (Model/Options selection and/or Approval Posture).
    pub fn apply(&mut self) -> Option<ModelPickerApplied> {
        if !self.can_apply() {
            return None;
        }
        let selection = if self.can_apply_focused_model() {
            let staged_selection = self.staged_selection()?.clone();
            if self.purpose.omits_default_options() {
                let model = offered_model(self.focused_model()?, self.purpose);
                Some(stage_selection(
                    &model,
                    Some(&staged_selection),
                    self.purpose,
                ))
            } else {
                (self.opened_selection.as_ref() != Some(&staged_selection))
                    .then_some(staged_selection)
            }
        } else {
            None
        };
        let selection = selection.map(|selection| match self.focused_model() {
            Some(model) => self.without_refused_modes(selection, model),
            None => selection,
        });
        let posture = self.pending_posture_request();
        let landing_posture = self.pending_landing_posture();
        self.close();
        Some(ModelPickerApplied {
            selection,
            posture,
            landing_posture,
        })
    }

    /// `selection` of `model`, naming no mode where none may be chosen: one its
    /// Server's user chose would have the whole of it refused.
    pub fn without_refused_modes(
        &self,
        selection: AgentSelection,
        model: &ModelDescriptor,
    ) -> AgentSelection {
        self.access
            .on(self.active_origin())
            .without_refused_modes(selection, model)
    }

    fn can_apply_focused_model(&self) -> bool {
        let Some(ModelListSelection::Model(key)) = self.selected.as_ref() else {
            return false;
        };
        let Some((provider_unavailable, model)) = self.listed_model_with_status(key) else {
            return false;
        };
        if provider_unavailable || model.availability != ModelAvailability::Available {
            return false;
        }
        let Some(staged) = self.staged_selection() else {
            return false;
        };
        let model = offered_model(model, self.purpose);
        let effective = selection_preserving_current_values(&model, staged);
        model.materialize_agent_selection(Some(&effective)).is_ok()
    }

    fn pending_posture_request(&self) -> Option<UpdateApprovalPostureRequest> {
        if self.purpose != ModelPickerPurpose::Session {
            return None;
        }
        let provider = self.active_posture_provider()?;
        match self.staged_postures.get(&provider) {
            Some(PendingPosture::Override(next)) => {
                let unchanged = self
                    .opened_posture
                    .as_ref()
                    .is_some_and(|opened| opened.pinned && opened.value == *next);
                (!unchanged && self.why_posture_not_allowed(next).is_none()).then(|| {
                    UpdateApprovalPostureRequest {
                        posture: Some(next.clone()),
                    }
                })
            }
            Some(PendingPosture::FollowSetting) => {
                let unchanged = self
                    .opened_posture
                    .as_ref()
                    .is_some_and(|opened| !opened.pinned);
                (!unchanged && self.why_setting_not_allowed(&provider).is_none())
                    .then_some(UpdateApprovalPostureRequest { posture: None })
            }
            Some(PendingPosture::KeepUnknown) | None => None,
        }
    }

    fn pending_landing_posture(&self) -> Option<LandingPostureChange> {
        if self.purpose != ModelPickerPurpose::Landing {
            return None;
        }
        let provider = self.active_posture_provider()?;
        // Never apply a posture belonging to a different Provider (or clear the
        // current Provider's override) when the focused Model cannot itself be
        // applied to switch the Landing to that Provider.
        if self.focused_model().is_some()
            && !self.can_apply_focused_model()
            && self
                .opened_selection
                .as_ref()
                .is_none_or(|sel| sel.provider != provider)
        {
            return None;
        }
        let staged = self
            .staged_postures
            .get(&provider)
            .cloned()
            .unwrap_or(PendingPosture::FollowSetting);
        match staged {
            PendingPosture::Override(next) => {
                let unchanged = self.opened_landing_posture.as_ref() == Some(&next);
                (!unchanged && self.why_posture_not_allowed(&next).is_none())
                    .then_some(LandingPostureChange::Override(next))
            }
            PendingPosture::FollowSetting => {
                let unchanged = self.opened_landing_posture.is_none();
                (!unchanged).then_some(LandingPostureChange::FollowSetting)
            }
            PendingPosture::KeepUnknown => None,
        }
    }

    fn active_posture_provider(&self) -> Option<ProviderId> {
        self.focused_model()
            .map(|model| model.provider.clone())
            .or_else(|| self.provider_scope.clone())
            .or_else(|| {
                self.opened_selection
                    .as_ref()
                    .map(|sel| sel.provider.clone())
            })
    }

    /// The catalog `origin`'s Server last gave for `provider`, if one is in
    /// hand. For the Origin the picker looks at, the list it shows stands in
    /// front of the cache while it is open, since it holds what the listing it
    /// asked for merged in, and behind it while closed; any other Origin has
    /// only its cache.
    fn listed_on(&self, origin: &Origin, provider: &ProviderId) -> Option<&ProviderModels> {
        fn find<'p>(
            providers: &'p [ProviderModels],
            provider: &ProviderId,
        ) -> Option<&'p ProviderModels> {
            providers
                .iter()
                .find(|candidate| &candidate.provider == provider)
        }
        let shown = || {
            (self.active_origin() == origin)
                .then(|| find(&self.providers, provider))
                .flatten()
        };
        let cached = || {
            self.cached_providers
                .get(origin)
                .and_then(|providers| find(providers, provider))
        };
        if self.open {
            shown().or_else(cached)
        } else {
            cached().or_else(shown)
        }
    }

    /// What `provider` on `origin` can do, as that Origin's catalog declares
    /// it, or as [`floor_capabilities`] says where no catalog in hand names
    /// it yet.
    pub fn capabilities_on(&self, origin: &Origin, provider: &ProviderId) -> ProviderCapabilities {
        self.listed_on(origin, provider)
            .and_then(|catalog| catalog.capabilities.clone())
            .unwrap_or_else(|| floor_capabilities(provider))
    }

    /// Which kind of Provider `provider` on `origin` is, where its catalog
    /// says.
    pub fn kind_on(&self, origin: &Origin, provider: &ProviderId) -> Option<ProviderKind> {
        self.listed_on(origin, provider)
            .and_then(|catalog| catalog.kind)
    }

    /// The Nerd Font glyph naming `provider` on `origin`: its own where it has
    /// one, the ACP Provider glyph where its catalog says it is one.
    pub fn glyph_on(&self, origin: &Origin, provider: &ProviderId) -> Option<char> {
        shaman_icons::provider_glyph_for(provider, self.kind_on(origin, provider))
    }

    /// The Nerd Font glyph naming `provider` on the Origin the picker browses,
    /// as [`Self::glyph_on`] resolves it.
    pub fn provider_glyph(&self, provider: &ProviderId) -> Option<char> {
        self.glyph_on(self.active_origin(), provider)
    }

    /// What `provider` on `origin` is called: its catalog's name for it, else
    /// a Native Provider's own name, else its identifier.
    pub fn display_name_on<'a>(&'a self, origin: &Origin, provider: &'a ProviderId) -> &'a str {
        self.listed_on(origin, provider).map_or_else(
            || name_without_catalog(provider),
            |catalog| catalog.display_name.as_str(),
        )
    }

    /// The Approval Posture reported on `origin`'s cached catalog for
    /// `provider`, if any.
    pub fn catalog_setting_posture(
        &self,
        origin: &Origin,
        provider: &ProviderId,
    ) -> Option<ApprovalPosture> {
        self.listed_on(origin, provider)
            .and_then(|catalog| catalog.approval_posture.clone())
    }

    /// Whether `provider` has an Approval Posture, as its listed catalog says
    /// (see [`ProviderModels::has_approval_posture`]); one listed nowhere yet has one
    /// where this build's Settings schema gives that Native Provider one.
    pub fn provider_has_approval_posture(&self, origin: &Origin, provider: &ProviderId) -> bool {
        self.listed_on(origin, provider).map_or_else(
            || native_provider_has_approval_posture(provider),
            ProviderModels::has_approval_posture,
        )
    }

    /// Which kind of posture `provider` takes: an ACP Provider's where its
    /// listed catalog says it is one, or, where none is listed, where the
    /// posture the picker was opened on is an ACP posture of its; otherwise
    /// the one this build's Settings schema gives that Native Provider, if any.
    fn posture_shape(&self, provider: &ProviderId) -> Option<PostureShape> {
        let opened_acp = |posture: &ApprovalPosture| {
            matches!(posture, ApprovalPosture::Acp { .. }) && posture.governs(provider)
        };
        let acp = match self
            .listed_provider(provider)
            .and_then(|catalog| catalog.kind)
        {
            Some(kind) => kind == ProviderKind::Acp,
            None => {
                self.opened_posture
                    .as_ref()
                    .is_some_and(|posture| opened_acp(&posture.value))
                    || self.opened_landing_posture.as_ref().is_some_and(opened_acp)
            }
        };
        if acp {
            return Some(PostureShape::Acp(provider.clone()));
        }
        ApprovalPosture::for_provider(
            provider,
            Some(ProviderKind::Native),
            &EffectiveSettings::default(),
        )
        .as_ref()
        .and_then(PostureShape::of)
    }

    // ---- Catalog lookup & readings ----

    /// `model` of `provider` as the catalog last heard from `origin` describes
    /// it.
    pub fn cached_model_on(
        &self,
        origin: &Origin,
        provider: &ProviderId,
        model: &ModelId,
    ) -> Option<&ModelDescriptor> {
        self.catalog_for(origin)
            .iter()
            .find(|catalog| &catalog.provider == provider)?
            .models
            .iter()
            .find(|descriptor| &descriptor.id == model)
    }

    /// What `origin`'s Server makes of `selection`, chosen there or on
    /// another machine, as the catalog last heard from it says.
    pub(crate) fn offer_on(&self, origin: &Origin, selection: &AgentSelection) -> ModelOffer {
        let Some(catalog) = self.cached_providers.get(origin) else {
            return ModelOffer::NotKnown;
        };
        let hosted = catalog
            .iter()
            .find(|hosted| hosted.provider == selection.provider)
            .map(|hosted| (&hosted.status, hosted.models.as_slice()));
        ModelOffer::of(selection, hosted, self.access.on(origin))
    }

    /// Why it is not known whether `origin`'s Server offers `selection`, where
    /// that is a failure to read its Models.
    pub(crate) fn why_models_unread(
        &self,
        origin: &Origin,
        selection: &AgentSelection,
    ) -> Option<&str> {
        match self.status_for(origin, &selection.provider) {
            Some(status) => why_unread(status),
            None => self.unread.get(origin).map(String::as_str),
        }
    }

    /// The concrete `ModelDescriptor` on `origin` for `current` (or that
    /// Origin's unique default Model when `current` is `None`), used by
    /// `AvailabilityContext::current_model` and reasoning-effort cycling.
    pub fn current_model_descriptor_on(
        &self,
        origin: &Origin,
        current: Option<&AgentSelection>,
    ) -> Option<&ModelDescriptor> {
        if let Some(current) = current {
            return self.cached_model_on(origin, &current.provider, &current.model);
        }
        let mut defaults = self.catalog_for(origin).iter().filter_map(default_model);
        let model = defaults.next()?;
        defaults.next().is_none().then_some(model)
    }

    /// What `provider` is called on the Origin the picker browses, as [`Self::display_name_on`] names it.
    pub fn provider_display_name<'a>(&'a self, provider: &'a ProviderId) -> &'a str {
        self.display_name_on(self.active_origin(), provider)
    }

    /// What `origin`'s catalog calls `model` of `provider`, else its
    /// identifier as [`model_named`] gives it.
    pub fn model_display_name_on(
        &self,
        origin: &Origin,
        provider: &ProviderId,
        model: &ModelId,
    ) -> String {
        self.listed_on(origin, provider)
            .and_then(|catalog| {
                catalog
                    .models
                    .iter()
                    .find(|descriptor| &descriptor.id == model)
            })
            .map(|descriptor| descriptor.display_name.clone())
            .unwrap_or_else(|| model_named(model).to_owned())
    }

    /// Names an Actual Model from its Origin's catalog using [`actual_model_row`],
    /// falling back to [`model_named`]. When a Subagent has no known Provider,
    /// search all Providers on that Origin in catalog order.
    pub fn actual_model_display_name_on(
        &self,
        origin: &Origin,
        provider: Option<&ProviderId>,
        model: &ModelId,
    ) -> String {
        let rows = self
            .catalog_for(origin)
            .iter()
            .filter(|catalog| provider.is_none_or(|id| &catalog.provider == id))
            .flat_map(|catalog| &catalog.models);
        actual_model_row(rows, model)
            .map(|descriptor| descriptor.display_name.clone())
            .unwrap_or_else(|| model_named(model).to_owned())
    }

    /// Remembers presentation metadata for `selection` as a fallback while no
    /// catalog names it.
    pub fn remember_selection(&mut self, selection: Option<&AgentSelection>) {
        let Some(selection) = selection else {
            let origin = self.origin.clone();
            self.selection_presentations
                .retain(|presentation| presentation.origin != origin);
            return;
        };
        let existing = self
            .selection_presentations
            .iter()
            .position(|presentation| presentation.origin == self.origin);
        if existing.is_some_and(|index| self.selection_presentations[index].selection == *selection)
        {
            return;
        }
        let provider = self.listed_on(&self.origin, &selection.provider);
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
            origin: self.origin.clone(),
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

    /// Parts of the summary of an Agent Selection on `origin`, as that Origin's
    /// catalog names them, matching the TUI's
    /// `ModelPicker::selection_readings_on`: Provider, Model, and each
    /// non-omitted Model Option in role order (ReasoningEffort, Context, Speed,
    /// RoutingTier).
    pub fn selection_readings_on(
        &self,
        origin: &Origin,
        selection: &AgentSelection,
        detailed: bool,
    ) -> Vec<SelectionReading> {
        let presentation = self.selection_presentations.iter().find(|presentation| {
            presentation.origin == *origin && presentation.selection == *selection
        });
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
            let model = SelectionReading::new(
                SelectionPart::Model,
                model_named(&selection.model).to_owned(),
            );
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
            let Some(value) = option_reading_label(descriptor, &selected.value) else {
                continue;
            };
            parts.push(SelectionReading::new(SelectionPart::Option, value));
        }
        parts
    }

    /// Summary readings for a Setting's pinned `AgentSelection` against `Origin::Local`:
    /// Provider display name, Model display name, and any explicit non-default non-user-only
    /// Model Option overrides in picker order. Returns `None` when the Model is not present
    /// in the local catalog so callers fall back to `provider · model`.
    pub fn setting_selection_readings(
        &self,
        selection: &AgentSelection,
    ) -> Option<Vec<SelectionReading>> {
        let listed = self.listed_on(&Origin::Local, &selection.provider)?;
        let model = listed
            .models
            .iter()
            .find(|model| model.id == selection.model)?;
        let mut parts = vec![
            SelectionReading::new(SelectionPart::Provider, listed.display_name.as_str()),
            SelectionReading::new(SelectionPart::Model, model.display_name.clone()),
        ];
        for descriptor in in_picker_order(&model.options) {
            if descriptor.role.is_the_users_alone() {
                continue;
            }
            let Some(selected) = selection
                .options
                .iter()
                .find(|selected| selected.id == descriptor.id)
            else {
                continue;
            };
            if selected.value == descriptor.default_selection().value {
                continue;
            }
            let Some(value) = option_reading_label(descriptor, &selected.value) else {
                continue;
            };
            parts.push(SelectionReading::new(SelectionPart::Option, value));
        }
        Some(parts)
    }

    // ---- Internal helpers ----

    fn cache(&self) -> &[ProviderModels] {
        self.cached_providers
            .get(self.active_origin())
            .map_or(&[], Vec::as_slice)
    }

    fn listed_provider(&self, provider: &ProviderId) -> Option<&ProviderModels> {
        self.listed_on(self.active_origin(), provider)
    }

    fn listed_model(&self, key: &ModelKey) -> Option<&ModelDescriptor> {
        self.listed_model_with_status(key).map(|(_, model)| model)
    }

    fn listed_model_with_status(&self, key: &ModelKey) -> Option<(bool, &ModelDescriptor)> {
        self.providers
            .iter()
            .filter(|provider| self.is_listed(provider))
            .find_map(|provider| {
                let provider_unavailable = is_unavailable(&provider.status);
                provider
                    .models
                    .iter()
                    .find(|model| ModelKey::from_model(model) == *key)
                    .map(|model| (provider_unavailable, model))
            })
    }

    fn is_listed(&self, provider: &ProviderModels) -> bool {
        !is_disabled(&provider.status)
            && self
                .provider_scope
                .as_ref()
                .is_none_or(|scope| *scope == provider.provider)
    }

    fn selectable(&self) -> Vec<ModelListSelection> {
        let mut selectable = Vec::new();
        for provider in &self.providers {
            if !self.is_listed(provider) {
                continue;
            }
            if !is_unavailable(&provider.status) {
                selectable.extend(
                    provider
                        .models
                        .iter()
                        .filter(|model| {
                            model.availability == ModelAvailability::Available
                                && model_matches(&self.query, model)
                        })
                        .map(|model| ModelListSelection::Model(ModelKey::from_model(model))),
                );
            }
            if provider_condition(&provider.status).is_some() {
                selectable.push(ModelListSelection::Retry(provider.provider.clone()));
            }
        }
        selectable
    }

    fn focus(&mut self, current: Option<&AgentSelection>, preserve_selection: bool) {
        let visible = self.selectable();
        if preserve_selection
            && self
                .selected
                .as_ref()
                .is_some_and(|selected| visible.contains(selected))
        {
            return;
        }
        if let Some(current) = current {
            let current = ModelListSelection::Model(ModelKey::from_selection(current));
            if visible.contains(&current) {
                self.selected = Some(current);
                return;
            }
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|selected| visible.contains(selected))
        {
            return;
        }
        let default_row = self
            .providers
            .iter()
            .filter(|provider| self.is_listed(provider) && !is_unavailable(&provider.status))
            .flat_map(|provider| &provider.models)
            .find(|model| {
                model.is_default
                    && model.availability == ModelAvailability::Available
                    && model_matches(&self.query, model)
            })
            .map(|model| ModelListSelection::Model(ModelKey::from_model(model)))
            .filter(|candidate| visible.contains(candidate));
        self.selected = default_row.or_else(|| visible.first().cloned());
    }

    fn ensure_staged_for_focused(&mut self) {
        let Some(model) = self.focused_model() else {
            return;
        };
        let model = offered_model(model, self.purpose);
        let key = ModelKey::from_model(&model);
        let opened = self.opened_selection.clone();
        let purpose = self.purpose;
        self.staged_options
            .entry(key)
            .or_insert_with(|| stage_selection(&model, opened.as_ref(), purpose));
    }

    fn effective_setting_posture(
        &self,
        provider: &ProviderId,
        settings: &EffectiveSettings,
    ) -> Option<ApprovalPosture> {
        if let Some(told) =
            self.told_setting_posture(self.active_origin(), provider, self.opened_posture.as_ref())
        {
            return Some(told);
        }
        if self.origin == Origin::Local {
            ApprovalPosture::for_provider(
                provider,
                self.kind_on(&Origin::Local, provider),
                settings,
            )
        } else {
            None
        }
    }
}

// ---- Posture descriptors from SCHEMA ----

fn setting_choice(key: &str, native_value: &str) -> Option<&'static SettingChoice> {
    SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == key)?
        .values
        .named()
        .iter()
        .find(|choice| choice.value == native_value)
}

fn setting_label(key: &str) -> &'static str {
    SCHEMA
        .iter()
        .find(|descriptor| descriptor.key == key)
        .map_or("", |descriptor| descriptor.label)
}

fn choice_words_or(key: &str, native_value: &'static str) -> &'static str {
    setting_choice(key, native_value).map_or(native_value, SettingChoice::words)
}

fn choice_meaning(key: &str, native_value: &str) -> &'static str {
    setting_choice(key, native_value)
        .and_then(SettingChoice::meaning)
        .unwrap_or("")
}

/// Names `posture` in plain words read from the schema's descriptors (B4), or
/// `"Unknown posture"` when any part of it is not known to this build.
pub fn posture_plain_words(posture: &ApprovalPosture) -> String {
    if !posture.is_known() {
        return UNKNOWN_POSTURE.to_owned();
    }
    match *posture {
        ApprovalPosture::Claude { permission_mode } => choice_words_or(
            setting_keys::PROVIDER_CLAUDE_PERMISSION_MODE,
            permission_mode.as_wire_value(),
        )
        .to_owned(),
        ApprovalPosture::Codex {
            approval_policy,
            sandbox_mode,
        } => {
            let policy = choice_words_or(
                setting_keys::PROVIDER_CODEX_APPROVAL_POLICY,
                codex_policy_native(approval_policy),
            );
            let sandbox = choice_words_or(
                setting_keys::PROVIDER_CODEX_SANDBOX_MODE,
                codex_sandbox_native(sandbox_mode),
            );
            format!("{policy} · {sandbox}")
        }
        ApprovalPosture::Copilot { permissions } => choice_words_or(
            setting_keys::PROVIDER_COPILOT_PERMISSIONS,
            copilot_native(permissions),
        )
        .to_owned(),
        ApprovalPosture::Acp { permissions, .. } => permissions
            .plain_words()
            .map_or(UNKNOWN_POSTURE, |plain| plain.words)
            .to_owned(),
        ApprovalPosture::Unknown => UNKNOWN_POSTURE.to_owned(),
    }
}

fn codex_policy_native(policy: CodexApprovalPolicy) -> &'static str {
    match policy {
        CodexApprovalPolicy::Untrusted => "untrusted",
        CodexApprovalPolicy::OnRequest => "on-request",
        CodexApprovalPolicy::Never => "never",
        CodexApprovalPolicy::Unknown => "unknown",
    }
}

fn codex_sandbox_native(sandbox: CodexSandboxMode) -> &'static str {
    match sandbox {
        CodexSandboxMode::ReadOnly => "read-only",
        CodexSandboxMode::WorkspaceWrite => "workspace-write",
        CodexSandboxMode::DangerFullAccess => "danger-full-access",
        CodexSandboxMode::Unknown => "unknown",
    }
}

fn copilot_native(permissions: CopilotPermissions) -> &'static str {
    match permissions {
        CopilotPermissions::Ask => "ask",
        CopilotPermissions::Auto => "auto",
        CopilotPermissions::AllowAll => "allowAll",
        CopilotPermissions::Unknown => "unknown",
    }
}

/// Which kind of posture a Provider takes, which decides the rows its
/// posture section offers: a Native Provider's own, or the one every ACP
/// Provider shares, under its own ID.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PostureShape {
    Claude,
    Codex,
    Copilot,
    Acp(ProviderId),
}

impl PostureShape {
    /// The shape of `posture`, or none for one this build does not know.
    fn of(posture: &ApprovalPosture) -> Option<Self> {
        match posture {
            ApprovalPosture::Claude { .. } => Some(Self::Claude),
            ApprovalPosture::Codex { .. } => Some(Self::Codex),
            ApprovalPosture::Copilot { .. } => Some(Self::Copilot),
            ApprovalPosture::Acp { provider_id, .. } => Some(Self::Acp(provider_id.clone())),
            ApprovalPosture::Unknown => None,
        }
    }
}

/// What a posture section marks on its rows: the staged choice, unless an
/// unknown posture is kept, which hides every mark.
#[derive(Clone, Copy)]
struct PostureMarks<'a> {
    staged: &'a PendingPosture,
    hidden: bool,
}

impl PostureMarks<'_> {
    /// Whether `value` is the override staged.
    fn overridden(self, value: &ApprovalPosture) -> bool {
        !self.hidden && matches!(self.staged, PendingPosture::Override(staged) if staged == value)
    }

    /// Whether the section follows its Provider's Setting.
    fn following(self) -> bool {
        !self.hidden && *self.staged == PendingPosture::FollowSetting
    }

    /// The row that follows the Provider's Setting, labelled `label` and
    /// naming what the Setting gives in `setting_words`.
    fn follow_row(self, label: String, setting_words: Option<String>) -> FollowSettingRow {
        FollowSettingRow {
            label,
            setting_words,
            active: self.following(),
            why_not_allowed: None,
        }
    }
}

/// What choosing `posture` in `dimension` of it sets where `access` holds this
/// side to a Posture Ceiling: `posture` itself where that is allowed, and, for
/// Codex, whose posture has two dimensions, the other brought down with it where
/// that alone keeps it past the ceiling. Otherwise why it may not be chosen.
pub fn posture_held_to(
    access: &RemoteAccess,
    posture: &ApprovalPosture,
    dimension: usize,
) -> Result<ApprovalPosture, String> {
    let Some(why) = access.why_posture_not_allowed(posture) else {
        return Ok(posture.clone());
    };
    codex_beside(posture, dimension)
        .into_iter()
        .find(|value| access.why_posture_not_allowed(value).is_none())
        .ok_or(why)
}

/// What a row of `dimension` of Codex's posture may be with the other
/// dimension lowered, the nearest first: its own value kept, and beside its
/// approval policy a narrower sandbox, or beside its sandbox a policy that
/// asks for more. Nothing for a posture of one dimension.
fn codex_beside(posture: &ApprovalPosture, dimension: usize) -> Vec<ApprovalPosture> {
    let ApprovalPosture::Codex {
        approval_policy,
        sandbox_mode,
    } = *posture
    else {
        return Vec::new();
    };
    if dimension == 0 {
        [CodexSandboxMode::WorkspaceWrite, CodexSandboxMode::ReadOnly]
            .map(|sandbox_mode| ApprovalPosture::Codex {
                approval_policy,
                sandbox_mode,
            })
            .to_vec()
    } else {
        [
            CodexApprovalPolicy::OnRequest,
            CodexApprovalPolicy::Untrusted,
        ]
        .map(|approval_policy| ApprovalPosture::Codex {
            approval_policy,
            sandbox_mode,
        })
        .to_vec()
    }
}

/// One value a posture row offers, and how a reader is told it.
struct PostureChoice {
    value: ApprovalPosture,
    native: &'static str,
    words: &'static str,
    meaning: &'static str,
}

/// The posture groups of a Provider of `shape`, whose Setting gives
/// `setting_posture`, ending in `follow`, the row that follows that Setting.
fn posture_groups(
    shape: &PostureShape,
    setting_posture: Option<&ApprovalPosture>,
    follow: FollowSettingRow,
    marks: PostureMarks<'_>,
) -> Vec<PostureDimensionGroup> {
    match shape {
        PostureShape::Claude => {
            const KEY: &str = setting_keys::PROVIDER_CLAUDE_PERMISSION_MODE;
            let setting = match setting_posture {
                Some(&ApprovalPosture::Claude { permission_mode }) => Some(permission_mode),
                _ => None,
            };
            vec![one_dimension_group(
                setting_label(KEY),
                [
                    ClaudePermissionMode::Default,
                    ClaudePermissionMode::AcceptEdits,
                    ClaudePermissionMode::DontAsk,
                    ClaudePermissionMode::BypassPermissions,
                    ClaudePermissionMode::Auto,
                ],
                setting,
                |permission_mode| {
                    let native = permission_mode.as_wire_value();
                    PostureChoice {
                        value: ApprovalPosture::Claude { permission_mode },
                        native,
                        words: choice_words_or(KEY, native),
                        meaning: choice_meaning(KEY, native),
                    }
                },
                follow,
                marks,
            )]
        }
        PostureShape::Copilot => {
            const KEY: &str = setting_keys::PROVIDER_COPILOT_PERMISSIONS;
            let setting = match setting_posture {
                Some(&ApprovalPosture::Copilot { permissions }) => Some(permissions),
                _ => None,
            };
            vec![one_dimension_group(
                setting_label(KEY),
                [
                    CopilotPermissions::Ask,
                    CopilotPermissions::Auto,
                    CopilotPermissions::AllowAll,
                ],
                setting,
                |permissions| {
                    let native = copilot_native(permissions);
                    PostureChoice {
                        value: ApprovalPosture::Copilot { permissions },
                        native,
                        words: choice_words_or(KEY, native),
                        meaning: choice_meaning(KEY, native),
                    }
                },
                follow,
                marks,
            )]
        }
        // The one dimension every ACP Provider has: Shaman's own permissions,
        // which it meets the Provider's permission requests with (ADR-0093).
        PostureShape::Acp(provider_id) => {
            let setting = match setting_posture {
                Some(&ApprovalPosture::Acp { permissions, .. }) => Some(permissions),
                _ => None,
            };
            vec![one_dimension_group(
                ACP_PERMISSIONS_LABEL,
                AcpPermissions::ALL,
                setting,
                |permissions| {
                    let native = permissions.as_wire_value();
                    let (words, meaning) = permissions
                        .plain_words()
                        .map_or((native, ""), |plain| (plain.words, plain.meaning));
                    PostureChoice {
                        value: ApprovalPosture::Acp {
                            provider_id: provider_id.clone(),
                            permissions,
                        },
                        native,
                        words,
                        meaning,
                    }
                },
                follow,
                marks,
            )]
        }
        PostureShape::Codex => codex_posture_groups(setting_posture, follow, marks),
    }
}

/// A posture of one dimension: a row for each of `values`, ticked where the
/// Setting gives it, then `follow`.
fn one_dimension_group<T: Copy + PartialEq>(
    label: &'static str,
    values: impl IntoIterator<Item = T>,
    setting: Option<T>,
    choice: impl Fn(T) -> PostureChoice,
    follow: FollowSettingRow,
    marks: PostureMarks<'_>,
) -> PostureDimensionGroup {
    let rows = values
        .into_iter()
        .map(|value| {
            let PostureChoice {
                value: posture,
                native,
                words,
                meaning,
            } = choice(value);
            PostureChoiceRow {
                native,
                words,
                meaning,
                overridden: marks.overridden(&posture),
                value: posture,
                from_setting: marks.following() && setting == Some(value),
                why_not_allowed: None,
            }
        })
        .collect();
    PostureDimensionGroup {
        label,
        rows,
        follow_setting: Some(follow),
    }
}

/// Codex's two dimensions, its approval policy and its sandbox, each row
/// keeping the other dimension where the staged override or the Setting
/// leaves it.
fn codex_posture_groups(
    setting_posture: Option<&ApprovalPosture>,
    follow: FollowSettingRow,
    marks: PostureMarks<'_>,
) -> Vec<PostureDimensionGroup> {
    let (setting_policy, setting_sandbox) = match setting_posture {
        Some(&ApprovalPosture::Codex {
            approval_policy,
            sandbox_mode,
        }) => (
            (approval_policy != CodexApprovalPolicy::Unknown).then_some(approval_policy),
            (sandbox_mode != CodexSandboxMode::Unknown).then_some(sandbox_mode),
        ),
        _ => (None, None),
    };
    let base_policy = match *marks.staged {
        PendingPosture::Override(ApprovalPosture::Codex {
            approval_policy, ..
        }) if approval_policy != CodexApprovalPolicy::Unknown => approval_policy,
        _ => setting_policy.unwrap_or(CodexApprovalPolicy::OnRequest),
    };
    let base_sandbox = match *marks.staged {
        PendingPosture::Override(ApprovalPosture::Codex { sandbox_mode, .. })
            if sandbox_mode != CodexSandboxMode::Unknown =>
        {
            sandbox_mode
        }
        _ => setting_sandbox.unwrap_or(CodexSandboxMode::WorkspaceWrite),
    };
    let policy_rows = [
        CodexApprovalPolicy::Untrusted,
        CodexApprovalPolicy::OnRequest,
        CodexApprovalPolicy::Never,
    ]
    .into_iter()
    .map(|policy| {
        let native = codex_policy_native(policy);
        PostureChoiceRow {
            native,
            words: choice_words_or(setting_keys::PROVIDER_CODEX_APPROVAL_POLICY, native),
            meaning: choice_meaning(setting_keys::PROVIDER_CODEX_APPROVAL_POLICY, native),
            value: ApprovalPosture::Codex {
                approval_policy: policy,
                sandbox_mode: base_sandbox,
            },
            overridden: !marks.hidden
                && matches!(
                    *marks.staged,
                    PendingPosture::Override(ApprovalPosture::Codex {
                        approval_policy,
                        ..
                    }) if approval_policy == policy
                ),
            from_setting: marks.following() && setting_policy == Some(policy),
            why_not_allowed: None,
        }
    })
    .collect();
    let sandbox_rows = [
        CodexSandboxMode::ReadOnly,
        CodexSandboxMode::WorkspaceWrite,
        CodexSandboxMode::DangerFullAccess,
    ]
    .into_iter()
    .map(|sandbox| {
        let native = codex_sandbox_native(sandbox);
        PostureChoiceRow {
            native,
            words: choice_words_or(setting_keys::PROVIDER_CODEX_SANDBOX_MODE, native),
            meaning: choice_meaning(setting_keys::PROVIDER_CODEX_SANDBOX_MODE, native),
            value: ApprovalPosture::Codex {
                approval_policy: base_policy,
                sandbox_mode: sandbox,
            },
            overridden: !marks.hidden
                && matches!(
                    *marks.staged,
                    PendingPosture::Override(ApprovalPosture::Codex { sandbox_mode, .. })
                        if sandbox_mode == sandbox
                ),
            from_setting: marks.following() && setting_sandbox == Some(sandbox),
            why_not_allowed: None,
        }
    })
    .collect();
    vec![
        PostureDimensionGroup {
            label: setting_label(setting_keys::PROVIDER_CODEX_APPROVAL_POLICY),
            rows: policy_rows,
            follow_setting: None,
        },
        PostureDimensionGroup {
            label: setting_label(setting_keys::PROVIDER_CODEX_SANDBOX_MODE),
            rows: sandbox_rows,
            follow_setting: Some(follow),
        },
    ]
}

// ---- Reasoning effort cycling ----

/// Advances the unique Reasoning Effort option to the next Provider-advertised
/// available choice, wrapping past the end.
pub fn cycle_reasoning_effort(
    model: &ModelDescriptor,
    current: Option<&AgentSelection>,
) -> ReasoningCycle {
    let mut reasoning = model
        .options
        .iter()
        .filter(|descriptor| descriptor.role == ModelOptionRole::ReasoningEffort);
    let Some(descriptor) = reasoning.next() else {
        return ReasoningCycle::Unavailable(format!(
            "{} has no reasoning effort option",
            model.display_name
        ));
    };
    if reasoning.next().is_some() {
        return ReasoningCycle::Unavailable(format!(
            "{} advertises more than one reasoning effort option",
            model.display_name
        ));
    }
    let ModelOptionKind::Select { choices, .. } = &descriptor.kind else {
        return ReasoningCycle::Unavailable(format!(
            "{} has no reasoning effort choices",
            model.display_name
        ));
    };
    let mut selection = if current.is_some_and(|selection| {
        selection.provider == model.provider && selection.model == model.id
    }) {
        selection_preserving_current_values(model, current.expect("same model was checked"))
    } else {
        model.default_agent_selection()
    };
    let current_choice = match selected_option_value(&selection, &descriptor.id) {
        Some(ModelOptionValue::Select { choice }) => Some(choice.clone()),
        _ => None,
    };
    let after_current = current_choice
        .as_ref()
        .and_then(|current| choices.iter().position(|choice| &choice.id == current))
        .map_or(0, |index| index + 1);
    let next = (0..choices.len())
        .map(|offset| &choices[(after_current + offset) % choices.len()])
        .find(|choice| choice.availability == ModelAvailability::Available);
    let Some(next) = next.filter(|next| Some(&next.id) != current_choice.as_ref()) else {
        return ReasoningCycle::Unavailable(format!(
            "{} has no alternate reasoning effort choice",
            model.display_name
        ));
    };
    let choice = next.id.clone();
    let value = selection
        .options
        .iter_mut()
        .find(|option| option.id == descriptor.id)
        .expect("a complete agent selection covers every advertised option");
    value.value = ModelOptionValue::Select { choice };
    ReasoningCycle::Advanced(selection)
}

// ---- Model Details formatting (matching TUI `model_details.rs` & `usage.rs`) ----

/// The glyph a list row compares a Model's relative price with.
pub const fn price_glyph(category: ModelPriceCategory) -> &'static str {
    match category {
        ModelPriceCategory::Low => "$",
        ModelPriceCategory::Medium => "$$",
        ModelPriceCategory::High => "$$$",
        ModelPriceCategory::VeryHigh => "$$$$",
        ModelPriceCategory::Unknown => "?",
    }
}

/// A relative price category in words for reading.
pub const fn price_category_words(category: ModelPriceCategory) -> &'static str {
    match category {
        ModelPriceCategory::Low => "Low",
        ModelPriceCategory::Medium => "Medium",
        ModelPriceCategory::High => "High",
        ModelPriceCategory::VeryHigh => "Very high",
        ModelPriceCategory::Unknown => "Unknown",
    }
}

/// A price as its Provider would write it: no more decimals than it has.
pub fn format_price(price: ModelPrice) -> String {
    let formatted = format!("{:.6}", price.as_units());
    formatted
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

/// Compact token count matching the TUI's `usage::compact_count` (`200K`, `1M`).
pub fn compact_count(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    let (divisor, suffix) = if value >= 1_000_000_000_000 {
        (1_000_000_000_000.0, "T")
    } else if value >= 1_000_000_000 {
        (1_000_000_000.0, "B")
    } else if value >= 1_000_000 {
        (1_000_000.0, "M")
    } else {
        (1_000.0, "K")
    };
    let scaled = value as f64 / divisor;
    let precision = if scaled < 10.0 {
        2
    } else if scaled < 100.0 {
        1
    } else {
        0
    };
    let formatted = format!("{scaled:.precision$}");
    let trimmed = if formatted.contains('.') {
        formatted.trim_end_matches('0').trim_end_matches('.')
    } else {
        &formatted
    };
    format!("{trimmed}{suffix}")
}

/// `markdown` with each `[text](address)` link written `text (address)`.
pub fn plain_links(markdown: &str) -> String {
    let mut plain = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(open) = rest.find('[') {
        let link = rest[open + 1..].split_once("](").and_then(|(text, after)| {
            let (address, after) = after.split_once(')')?;
            (!text.contains('[')).then_some((text, address, after))
        });
        let Some((text, address, after)) = link else {
            plain.push_str(&rest[..=open]);
            rest = &rest[open + 1..];
            continue;
        };
        plain.push_str(&rest[..open]);
        plain.push_str(&format!("{text} ({address})"));
        rest = after;
    }
    plain.push_str(rest);
    plain
}

/// Formats `details.prices` into a structured table matching the TUI's `model_details.rs`.
pub fn price_table(details: &ModelDetails) -> Option<PriceTable> {
    let prices = details.prices.as_ref()?;
    type Cell = fn(&ModelPriceTier) -> Option<String>;
    fn price(price: Option<ModelPrice>) -> Option<String> {
        price.map(format_price)
    }
    let defs: [(&'static str, Cell); 6] = [
        ("Prompt limit", |tier| {
            tier.max_prompt_tokens.map(compact_count)
        }),
        ("Input", |tier| price(tier.input)),
        ("Output", |tier| price(tier.output)),
        ("Cache read", |tier| price(tier.cache_read)),
        ("Cache write", |tier| price(tier.cache_write)),
        ("Cache write 1h", |tier| price(tier.cache_write_1h)),
    ];
    let rows = defs
        .into_iter()
        .filter_map(|(label, cell)| {
            let cells: Vec<Option<String>> = prices.tiers.iter().map(cell).collect();
            cells.iter().any(Option::is_some).then(|| PriceTableRow {
                label,
                cells: cells
                    .into_iter()
                    .map(|cell| cell.unwrap_or_else(|| "–".to_owned()))
                    .collect(),
            })
        })
        .collect::<Vec<_>>();
    let tier_headers = if prices.tiers.len() > 1 {
        prices.tiers.iter().map(|tier| tier.label.clone()).collect()
    } else {
        Vec::new()
    };
    Some(PriceTable {
        heading: format!(
            "{} per {} tokens",
            prices.unit,
            compact_count(prices.per_tokens)
        ),
        tier_headers,
        rows,
    })
}

/// Whether `model` carries any details beyond its name and id.
pub fn has_details(model: &ModelDescriptor) -> bool {
    model.details != ModelDetails::default() || !model.description.is_empty()
}

// ---- Catalog normalization & staging internals ----

fn option_reading_label(
    descriptor: &ModelOptionDescriptor,
    value: &ModelOptionValue,
) -> Option<String> {
    match (&descriptor.kind, value) {
        (ModelOptionKind::Select { choices, .. }, ModelOptionValue::Select { choice }) => Some(
            choices
                .iter()
                .find(|candidate| candidate.id == *choice)
                .map_or_else(|| choice.to_string(), |choice| choice.label.clone()),
        ),
        (ModelOptionKind::Toggle { .. }, ModelOptionValue::Toggle { enabled }) => {
            Some(if *enabled { "On" } else { "Off" }.to_owned())
        }
        _ => None,
    }
}

/// `model` as offered for `purpose`: with user-only Model Options stripped in Setting mode.
fn offered_model(model: &ModelDescriptor, purpose: ModelPickerPurpose) -> ModelDescriptor {
    if purpose.strips_user_only_options() {
        model.clone().without_the_users_own_options()
    } else {
        model.clone()
    }
}

fn stage_selection(
    model: &ModelDescriptor,
    current: Option<&AgentSelection>,
    purpose: ModelPickerPurpose,
) -> AgentSelection {
    let current = current
        .filter(|selection| selection.provider == model.provider && selection.model == model.id);
    if purpose.omits_default_options() {
        let options = match current {
            Some(current) => model
                .options
                .iter()
                .filter_map(|descriptor| {
                    let default = descriptor.default_selection();
                    current
                        .options
                        .iter()
                        .find(|selection| selection.id == descriptor.id)
                        .filter(|named| **named != default)
                        .cloned()
                })
                .collect(),
            None => Vec::new(),
        };
        return AgentSelection {
            provider: model.provider.clone(),
            model: model.id.clone(),
            options,
        };
    }
    current.map_or_else(
        || model.default_agent_selection(),
        |current| selection_preserving_current_values(model, current),
    )
}

fn selection_preserving_current_values(
    model: &ModelDescriptor,
    current: &AgentSelection,
) -> AgentSelection {
    AgentSelection {
        provider: model.provider.clone(),
        model: model.id.clone(),
        options: model
            .options
            .iter()
            .filter_map(|descriptor| {
                let default = descriptor.default_selection();
                let named = current
                    .options
                    .iter()
                    .find(|selection| selection.id == descriptor.id)
                    .cloned();
                if descriptor.role.is_the_users_alone() {
                    named.filter(|named| *named != default)
                } else {
                    Some(named.unwrap_or(default))
                }
            })
            .collect(),
    }
}

fn apply_option_value(
    staged: &mut AgentSelection,
    descriptor: &ModelOptionDescriptor,
    value: ModelOptionValue,
    purpose: ModelPickerPurpose,
) {
    // Taking the default of a Setting's option, or of an option only the user
    // chooses (such as RoutingTier), names none, which already means the
    // Provider's default.
    if (purpose.omits_default_options() || descriptor.role.is_the_users_alone())
        && value == descriptor.default_selection().value
    {
        staged
            .options
            .retain(|selection| selection.id != descriptor.id);
        return;
    }
    if let Some(selection) = staged
        .options
        .iter_mut()
        .find(|selection| selection.id == descriptor.id)
    {
        selection.value = value;
    } else {
        staged.options.push(ModelOptionSelection {
            id: descriptor.id.clone(),
            value,
        });
    }
}

fn shown_option_value(
    selection: &AgentSelection,
    descriptor: &ModelOptionDescriptor,
) -> Option<ModelOptionValue> {
    selected_option_value(selection, &descriptor.id)
        .cloned()
        .or_else(|| Some(descriptor.default_selection().value))
}

fn selected_option_value<'a>(
    selection: &'a AgentSelection,
    option: &ModelOptionId,
) -> Option<&'a ModelOptionValue> {
    selection
        .options
        .iter()
        .find(|selection| &selection.id == option)
        .map(|selection| &selection.value)
}

fn option_value_is_available(descriptor: &ModelOptionDescriptor, value: &ModelOptionValue) -> bool {
    match (&descriptor.kind, value) {
        (ModelOptionKind::Select { choices, .. }, ModelOptionValue::Select { choice }) => {
            choices.iter().any(|candidate| {
                candidate.id == *choice && candidate.availability == ModelAvailability::Available
            })
        }
        (ModelOptionKind::Toggle { .. }, ModelOptionValue::Toggle { .. }) => true,
        _ => false,
    }
}

fn merge_providers(existing_providers: &mut Vec<ProviderModels>, incoming: Vec<ProviderModels>) {
    for provider in existing_providers.iter_mut() {
        let Some(update) = incoming
            .iter()
            .find(|catalog| catalog.provider == provider.provider)
        else {
            for model in &mut provider.models {
                model.availability = ModelAvailability::Unavailable;
            }
            continue;
        };
        provider.status = update.status.clone();
        provider.display_name.clone_from(&update.display_name);
        provider
            .approval_posture
            .clone_from(&update.approval_posture);
        provider.kind = update.kind;
        provider.capabilities.clone_from(&update.capabilities);
        for existing in &mut provider.models {
            if let Some(model) = update.models.iter().find(|model| model.id == existing.id) {
                *existing = model.clone();
            } else {
                existing.availability = ModelAvailability::Unavailable;
            }
        }
        let mut additions = update
            .models
            .iter()
            .filter(|model| {
                !provider
                    .models
                    .iter()
                    .any(|existing| existing.id == model.id)
            })
            .cloned()
            .collect::<Vec<_>>();
        sort_models(&mut additions);
        provider.models.extend(additions);
    }
    let mut additions = incoming
        .into_iter()
        .filter(|incoming| {
            !existing_providers
                .iter()
                .any(|existing| existing.provider == incoming.provider)
        })
        .collect::<Vec<_>>();
    additions.sort_by(|left, right| left.provider.as_str().cmp(right.provider.as_str()));
    existing_providers.extend(additions);
}

fn failed_listing(
    mut providers: Vec<ProviderModels>,
    scope: Option<&ProviderId>,
    error: &str,
) -> Vec<ProviderModels> {
    if providers.is_empty() {
        let provider = scope.cloned().unwrap_or_else(|| ProviderId::new("catalog"));
        providers.push(ProviderModels {
            display_name: provider.to_string(),
            provider,
            models: Vec::new(),
            status: ProviderCatalogStatus::Failed {
                message: error.to_owned(),
            },
            approval_posture: None,
            kind: None,
            capabilities: None,
        });
    } else {
        for provider in &mut providers {
            provider.status = ProviderCatalogStatus::Stale {
                message: error.to_owned(),
            };
        }
    }
    providers
}

fn default_model(provider: &ProviderModels) -> Option<&ModelDescriptor> {
    if is_unavailable(&provider.status) || is_disabled(&provider.status) {
        return None;
    }
    provider.models.iter().find(|model| model.is_default)
}

fn normalize_catalog(mut catalog: Vec<ProviderModelCatalog>) -> Vec<ProviderModels> {
    catalog.sort_by(|left, right| left.provider.as_str().cmp(right.provider.as_str()));
    catalog.into_iter().map(normalize_provider).collect()
}

fn normalize_provider(mut catalog: ProviderModelCatalog) -> ProviderModels {
    sort_models(&mut catalog.models);
    if is_unavailable(&catalog.status) {
        for model in &mut catalog.models {
            model.availability = ModelAvailability::Unavailable;
        }
    }
    ProviderModels {
        provider: catalog.provider,
        display_name: catalog.display_name,
        models: catalog.models,
        status: catalog.status,
        approval_posture: catalog.approval_posture,
        kind: catalog.kind,
        capabilities: catalog.capabilities,
    }
}

fn sort_models(models: &mut [ModelDescriptor]) {
    models.sort_by(|left, right| {
        left.display_name
            .to_lowercase()
            .cmp(&right.display_name.to_lowercase())
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
}

fn model_matches(query: &str, model: &ModelDescriptor) -> bool {
    fuzzy_matches(query, &model.display_name) || fuzzy_matches(query, model.id.as_str())
}

#[derive(Clone, Copy, Debug)]
enum ProviderCondition<'a> {
    Failing(&'a str),
    Unavailable {
        reason: ProviderUnavailability,
        message: &'a str,
        fix: &'a str,
    },
}

fn provider_condition(status: &ProviderCatalogStatus) -> Option<ProviderCondition<'_>> {
    match status {
        ProviderCatalogStatus::Stale { message } | ProviderCatalogStatus::Failed { message } => {
            Some(ProviderCondition::Failing(message))
        }
        ProviderCatalogStatus::Unavailable {
            reason,
            message,
            fix,
        } => Some(ProviderCondition::Unavailable {
            reason: *reason,
            message,
            fix,
        }),
        ProviderCatalogStatus::Fresh
        | ProviderCatalogStatus::Warning { .. }
        | ProviderCatalogStatus::Refreshing
        | ProviderCatalogStatus::Disabled => None,
        ProviderCatalogStatus::Unknown => Some(ProviderCondition::Failing(
            "Its models stand in a way this Shaman does not know",
        )),
    }
}

fn is_unavailable(status: &ProviderCatalogStatus) -> bool {
    matches!(
        provider_condition(status),
        Some(ProviderCondition::Unavailable { .. })
    )
}

/// Whether a Provider that lists no Models may only not have listed them yet.
fn still_to_be_listed(status: &ProviderCatalogStatus) -> bool {
    matches!(
        status,
        ProviderCatalogStatus::Refreshing
            | ProviderCatalogStatus::Stale { .. }
            | ProviderCatalogStatus::Failed { .. }
            | ProviderCatalogStatus::Unknown
    )
}

/// Why a Provider's Models could not be read as they stand now, where that is
/// how it stands.
pub fn why_unread(status: &ProviderCatalogStatus) -> Option<&str> {
    match status {
        ProviderCatalogStatus::Failed { message } | ProviderCatalogStatus::Stale { message } => {
            Some(message)
        }
        _ => None,
    }
}

fn is_disabled(status: &ProviderCatalogStatus) -> bool {
    matches!(status, ProviderCatalogStatus::Disabled)
}
