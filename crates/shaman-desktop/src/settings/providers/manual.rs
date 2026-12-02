//! The form defining an ACP Provider by hand (spec #919, Slice G): the Providers tab's subview writing a new
//! definition, or editing one the user wrote, through the Server's `PUT /v1/providers/manual/{id}`.
//!
//! It is one centred column, scrolled where it outgrows the sheet: the ID, slug-checked as it is typed and locked once
//! the definition exists; the display name; the command; the arguments one to a row; and the environment one variable
//! to a row, each value masked until the reader reveals it, row by row or all at once. Saving judges the draft as the
//! Server judges one, through `shaman-client-model`'s [`provider_management::ManualDraft`], and refuses a new
//! definition under an ID the user defined by hand already; it says what is wrong beneath the field at fault and
//! scrolls there. What the Server refuses (a `409 Conflict` among it) stands in a banner over the form.
//!
//! The values of `acp.env` are the user's secrets (ADR-0043). Each is held in a secure `TextEdit`, which tells no value
//! where it is formatted for debugging and which Rune wipes as it drops, as it wipes every copy of a `TextEdit`, the
//! view's own each frame included; the form's own `Debug` names the variables alone, and the form, with every value,
//! goes as the reader leaves it by any way. The definition a save sends holds the values as plain strings, as the
//! Server takes them, until the request is carried out.

use std::collections::BTreeMap;
use std::fmt;

use rune::{El, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, TextInput};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::provider_management::{
    self, ManualDraft, ManualDraftRefusal, ManualField,
};
use shaman_protocol::{
    AcpEnv, AcpLaunchRefusal, ManualAcpProvider, ManualAcpProviderSaved, ProviderId,
    ProviderInventory,
};

use super::{
    FOOTER_HEIGHT, Geometry, ProvidersSubject, ProvidersView, SUBVIEW_KEY, providers_ask, runs,
    runs_on,
};
use crate::controls::busy_button;
use crate::run::Ask;
use crate::run::own::{ProviderFailure, ProvidersRequest};
use crate::window::Window;

#[cfg(test)]
mod tests;

/// The widest the form's column grows, centred in the sheet.
pub(crate) const FORM_MAX_WIDTH: f32 = 620.0;

/// The height of the form's own footer, holding "Cancel" and the save button.
const FORM_FOOTER_HEIGHT: f32 = 56.0;

/// Element keys of the form.
pub(crate) const FORM_KEY: &str = "settings-manual-form";
pub(crate) const SCROLL_KEY: &str = "settings-manual-scroll";
pub(crate) const FIELDS_KEY: &str = "settings-manual-fields";
pub(crate) const BANNER_KEY: &str = "settings-manual-banner";
pub(crate) const ID_KEY: &str = "settings-manual-id";
pub(crate) const ID_HINT_KEY: &str = "settings-manual-id-hint";
pub(crate) const ID_LOCK_KEY: &str = "settings-manual-id-lock";
pub(crate) const NAME_KEY: &str = "settings-manual-name";
pub(crate) const COMMAND_KEY: &str = "settings-manual-command";
pub(crate) const ADD_ARGUMENT_KEY: &str = "settings-manual-add-argument";
pub(crate) const ADD_VARIABLE_KEY: &str = "settings-manual-add-variable";
pub(crate) const REVEAL_ALL_KEY: &str = "settings-manual-reveal-all";
pub(crate) const SAVE_KEY: &str = "settings-manual-save";
pub(crate) const CANCEL_KEY: &str = "settings-manual-cancel";

/// Element key of the error line beneath `field`, or beneath one row of it.
pub(crate) fn error_key(field: ManualField, row: Option<usize>) -> String {
    let field = match field {
        ManualField::Id => "id",
        ManualField::DisplayName => "name",
        ManualField::Command => "command",
        ManualField::Arguments => "arguments",
        ManualField::Environment => "environment",
    };
    match row {
        Some(row) => format!("settings-manual-error-{field}-{row}"),
        None => format!("settings-manual-error-{field}"),
    }
}

/// Element keys of an argument's row: its field and what removes it.
pub(crate) fn argument_key(row: usize) -> String {
    format!("settings-manual-argument-{row}")
}
pub(crate) fn remove_argument_key(row: usize) -> String {
    format!("settings-manual-argument-remove-{row}")
}

/// Element keys of a variable's row: its name, its value, what reveals the value, and what removes the row.
pub(crate) fn variable_name_key(row: usize) -> String {
    format!("settings-manual-variable-name-{row}")
}
pub(crate) fn variable_value_key(row: usize) -> String {
    format!("settings-manual-variable-value-{row}")
}
pub(crate) fn reveal_key(row: usize) -> String {
    format!("settings-manual-variable-reveal-{row}")
}
pub(crate) fn remove_variable_key(row: usize) -> String {
    format!("settings-manual-variable-remove-{row}")
}

/// One variable of the environment as the form edits it. Its value is a secure `TextEdit`.
#[derive(Clone)]
pub(crate) struct VariableRow {
    pub(crate) name: TextEdit,
    pub(crate) value: TextEdit,
    pub(crate) revealed: bool,
}

impl VariableRow {
    pub(crate) fn new(name: &str, value: &str) -> Self {
        Self {
            name: TextEdit::new(name),
            value: secret(value),
            revealed: false,
        }
    }

    /// A variable named `name` set to `value`, revealed where `revealed`, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn for_scene(name: &str, value: &str, revealed: bool) -> Self {
        Self {
            revealed,
            ..Self::new(name, value)
        }
    }

    fn is_empty(&self) -> bool {
        self.name.text.is_empty() && self.value.text.is_empty()
    }
}

/// A secure `TextEdit` holding `value`.
pub(crate) fn secret(value: &str) -> TextEdit {
    let mut secret = TextEdit::default();
    secret.set_secure(true);
    secret.replace_text(value);
    secret
}

impl fmt::Debug for VariableRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VariableRow")
            .field("name", &self.name.text)
            .field("revealed", &self.revealed)
            .finish_non_exhaustive()
    }
}

/// One field of the form a reader types into.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FormEdit {
    Id,
    DisplayName,
    Command,
    Argument(usize),
    VariableName(usize),
    VariableValue(usize),
}

/// What the window holds of the form while it is open.
#[derive(Clone, Debug)]
pub(crate) struct ManualForm {
    /// The Provider whose definition is edited, or none for a new one.
    pub(crate) editing: Option<ProviderId>,
    pub(crate) id: TextEdit,
    pub(crate) display_name: TextEdit,
    pub(crate) command: TextEdit,
    pub(crate) args: Vec<TextEdit>,
    pub(crate) env: Vec<VariableRow>,
    /// Why the draft was refused as it was last saved, until it is edited again.
    refusal: Option<ManualDraftRefusal>,
    /// The save in flight, while one is.
    saving: Option<u64>,
    /// What the Server refused the last save with.
    failure: Option<ProviderFailure>,
}

impl ManualForm {
    /// An empty form for a new definition.
    pub(crate) fn new() -> Self {
        Self {
            editing: None,
            id: TextEdit::default(),
            display_name: TextEdit::default(),
            command: TextEdit::default(),
            args: Vec::new(),
            env: Vec::new(),
            refusal: None,
            saving: None,
            failure: None,
        }
    }

    /// The form editing the user's `definition` of `provider`.
    pub(crate) fn editing(provider: &ProviderId, definition: &ManualAcpProvider) -> Self {
        Self {
            editing: Some(provider.clone()),
            id: TextEdit::new(provider.as_str()),
            display_name: TextEdit::new(definition.display_name.clone().unwrap_or_default()),
            command: TextEdit::new(definition.acp.command.clone()),
            args: definition.acp.args.iter().map(TextEdit::new).collect(),
            env: definition
                .acp
                .env
                .variables()
                .map(|(name, value)| VariableRow::new(name, value))
                .collect(),
            ..Self::new()
        }
    }

    /// The form for `editing` among what `inventory` lists, or a new one where `editing` is none; none where the
    /// inventory holds no definition by hand of it.
    pub(crate) fn opening(
        inventory: Option<&ProviderInventory>,
        editing: Option<&ProviderId>,
    ) -> Option<Self> {
        let Some(provider) = editing else {
            return Some(Self::new());
        };
        let definition = inventory?.entry(provider)?.manual.as_ref()?;
        Some(Self::editing(provider, definition))
    }

    /// The field `which` names, where the form holds it.
    fn edit_mut(&mut self, which: FormEdit) -> Option<&mut TextEdit> {
        match which {
            FormEdit::Id => Some(&mut self.id),
            FormEdit::DisplayName => Some(&mut self.display_name),
            FormEdit::Command => Some(&mut self.command),
            FormEdit::Argument(row) => self.args.get_mut(row),
            FormEdit::VariableName(row) => self.env.get_mut(row).map(|variable| &mut variable.name),
            FormEdit::VariableValue(row) => {
                self.env.get_mut(row).map(|variable| &mut variable.value)
            }
        }
    }

    /// The Provider and definition the form makes, or why it makes none. The ID, the command and the arguments are
    /// judged by the shared draft; the environment is built from its rows as they stand, so a refusal names the row at
    /// fault; and a new definition under an ID the user defined by hand already is refused.
    fn definition(
        &self,
        inventory: Option<&ProviderInventory>,
    ) -> Result<(ProviderId, ManualAcpProvider), ManualDraftRefusal> {
        let draft = ManualDraft {
            id: self.id.text.clone(),
            display_name: self.display_name.text.clone(),
            command: self.command.text.clone(),
            args: self.args.iter().map(|arg| arg.text.clone()).collect(),
            env: Vec::new(),
        };
        let (provider, mut definition) = draft.definition()?;
        let refuse = |row: Option<usize>, message: String| ManualDraftRefusal {
            field: ManualField::Environment,
            row,
            message,
        };
        let mut env = BTreeMap::new();
        for (row, variable) in self.env.iter().enumerate() {
            if variable.is_empty() {
                continue;
            }
            let name = variable.name.text.as_str();
            if name.is_empty() {
                return Err(refuse(Some(row), "Name this variable".to_owned()));
            }
            if env
                .insert(name.to_owned(), variable.value.text.clone())
                .is_some()
            {
                return Err(refuse(Some(row), format!("{name} is set twice")));
            }
        }
        definition.acp.env = AcpEnv::new(env);
        if let Some(refusal) = definition.acp.refusal() {
            let name = match &refusal {
                AcpLaunchRefusal::EmptyEnvName { place }
                | AcpLaunchRefusal::EnvNameMalformed { place } => definition
                    .acp
                    .env
                    .names()
                    .nth(place.saturating_sub(1))
                    .map(str::to_owned),
                AcpLaunchRefusal::EnvValueHoldsNul { name } => Some(name.clone()),
                _ => None,
            };
            let row = name.and_then(|name| {
                self.env
                    .iter()
                    .position(|variable| variable.name.text == name)
            });
            return Err(refuse(row, format!("Not usable: {refusal}")));
        }
        if let Some(refusal) =
            provider_management::defined_already(inventory, self.editing.as_ref(), &provider)
        {
            return Err(refusal);
        }
        Ok((provider, definition))
    }

    /// The error shown beneath `field`, or one row of it: a new definition's ID is judged as it is typed.
    fn error(&self, field: ManualField, row: Option<usize>) -> Option<String> {
        if field == ManualField::Id
            && self.editing.is_none()
            && !self.id.text.trim().is_empty()
            && let Some(live) = provider_management::id_refusal(&self.id.text)
        {
            return row.is_none().then_some(live);
        }
        self.refusal
            .as_ref()
            .filter(|refusal| refusal.field == field && refusal.row == row)
            .map(|refusal| refusal.message.clone())
    }

    /// Whether every variable's value is revealed.
    fn all_revealed(&self) -> bool {
        !self.env.is_empty() && self.env.iter().all(|row| row.revealed)
    }

    /// Takes what saving the draft as it stands would refuse, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_refused(&mut self) {
        self.refusal = self.definition(None).err();
    }

    /// Takes `failure` as the Server's answer to the last save, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_failure(&mut self, failure: ProviderFailure) {
        self.failure = Some(failure);
    }
}

impl ProvidersView {
    /// The field `which` of the open form, for Rune to edit; where the form or the row is gone, a stray field of its
    /// own takes what is typed, which nothing reads.
    pub(crate) fn form_edit(&mut self, which: FormEdit) -> &mut TextEdit {
        match self.manual.as_mut().and_then(|form| form.edit_mut(which)) {
            Some(edit) => edit,
            None => &mut self.stray_edit,
        }
    }
}

impl Window {
    /// Opens the form: a new definition, or the one of `editing` the user wrote.
    pub(crate) fn open_manual_form(&mut self, editing: Option<ProviderId>, tx: &mut Tx) {
        let view = &mut self.settings.providers;
        let Some(form) = ManualForm::opening(view.inventory.as_ref(), editing.as_ref()) else {
            return;
        };
        view.manual = Some(form);
        self.open_providers_subview(super::ProvidersSubview::ManualForm { editing }, tx);
    }

    /// Answers the form's semantic commands while it is open, answering whether `command` was one of them.
    pub(crate) fn run_manual_form_command(
        &mut self,
        command: SemanticCommandId,
        subject: ProvidersSubject,
        tx: &mut Tx,
    ) -> bool {
        match (command, subject) {
            (SemanticCommandId::ManualFormRevealToggle, ProvidersSubject::Variable(row)) => {
                if let Some(variable) = self
                    .manual_form_mut()
                    .and_then(|form| form.env.get_mut(row))
                {
                    variable.revealed = !variable.revealed;
                }
            }
            (SemanticCommandId::ManualFormRevealToggle, _) => self.toggle_reveal_all(),
            (SemanticCommandId::ManualFormRemoveRow, ProvidersSubject::Argument(row)) => {
                if let Some(form) = self.manual_form_mut()
                    && row < form.args.len()
                {
                    form.args.remove(row);
                    form.refusal = None;
                }
            }
            (SemanticCommandId::ManualFormRemoveRow, ProvidersSubject::Variable(row)) => {
                if let Some(form) = self.manual_form_mut()
                    && row < form.env.len()
                {
                    form.env.remove(row);
                    form.refusal = None;
                }
            }
            (SemanticCommandId::ManualFormSave, _) => self.save_manual_form(tx),
            (SemanticCommandId::ManualFormCancel, _) => return self.leave_providers_subview(tx),
            _ => return false,
        }
        true
    }

    fn manual_form_mut(&mut self) -> Option<&mut ManualForm> {
        self.settings.providers.manual.as_mut()
    }

    /// Clears what was said of the draft as it was last saved, now that it is edited.
    pub(crate) fn manual_form_edited(&mut self) {
        if let Some(form) = self.manual_form_mut() {
            form.refusal = None;
        }
    }

    /// Reveals every variable's value where any is masked, and else masks them all.
    fn toggle_reveal_all(&mut self) {
        if let Some(form) = self.manual_form_mut() {
            let reveal = !form.all_revealed();
            for row in &mut form.env {
                row.revealed = reveal;
            }
        }
    }

    /// Judges the draft and, where it makes a definition, asks the Server to save it; where it makes none, says why
    /// beneath the field at fault and scrolls there.
    pub(crate) fn save_manual_form(&mut self, tx: &mut Tx) {
        let view = &self.settings.providers;
        let Some(form) = view.manual.as_ref().filter(|form| form.saving.is_none()) else {
            return;
        };
        match form.definition(view.inventory.as_ref()) {
            Ok((provider, definition)) => {
                let request_id = self.settings.providers.take_request_id();
                if let Some(form) = self.manual_form_mut() {
                    form.refusal = None;
                    form.failure = None;
                    form.saving = Some(request_id);
                }
                self.reply(vec![providers_ask(ProvidersRequest::DefineManual {
                    request_id,
                    provider,
                    definition,
                })]);
            }
            Err(refusal) => {
                tx.announce(refusal.message.clone(), LiveRegion::Assertive);
                tx.scroll_into_view_in(SCROLL_KEY, error_key(refusal.field, refusal.row));
                if let Some(form) = self.manual_form_mut() {
                    form.failure = None;
                    form.refusal = Some(refusal);
                }
            }
        }
    }

    /// Takes the Server's answer to a save of the form, answering the asks it owes; none where it was no save in
    /// flight, the form having gone with whatever it held. A save that went through closes the form on the Provider
    /// as now hosted, noting what drained; one refused stays open with the banner scrolled into view.
    pub(crate) fn take_manual_defined(
        &mut self,
        tx: &mut Tx,
        request_id: u64,
        result: Result<Box<ManualAcpProviderSaved>, ProviderFailure>,
    ) -> Vec<Ask> {
        let Some(form) = self
            .manual_form_mut()
            .filter(|form| form.saving == Some(request_id))
        else {
            return Vec::new();
        };
        form.saving = None;
        let saved = match result {
            Ok(saved) => saved,
            Err(failure) => {
                // The banner is a live region, which says it.
                form.failure = Some(failure);
                tx.scroll_into_view_in(SCROLL_KEY, BANNER_KEY);
                return Vec::new();
            }
        };
        let provider = saved.provider.id.clone();
        let note = match provider_management::draining_note(saved.draining_sessions) {
            Some(draining) => format!("Saved. {draining}"),
            None => "Saved.".to_owned(),
        };
        tx.announce(note.clone(), LiveRegion::Polite);
        let view = &mut self.settings.providers;
        // Listed as the Server now hosts it at once, so it is the one shown until the read owed answers.
        if let Some(inventory) = view.inventory.as_mut() {
            match inventory
                .providers
                .iter_mut()
                .find(|entry| entry.id == provider)
            {
                Some(entry) => *entry = saved.provider,
                None => inventory.providers.push(saved.provider),
            }
        }
        view.notice = Some((provider.clone(), note));
        view.selected = Some(provider);
        self.leave_providers_subview(tx);
        self.settings.providers.begin_read().into_iter().collect()
    }
}

/// A field's label over it.
fn label(words: &str, kit: &Kit) -> El {
    text(words.to_owned())
        .font(kit.ty.small_medium)
        .color(kit.c.text_muted)
}

/// A muted line of help beneath a field.
fn hint(words: impl Into<String>, kit: &Kit) -> El {
    text(words.into())
        .font(kit.ty.small)
        .color(kit.c.text_faint)
        .wrap()
}

/// The error line beneath a field, keyed so it is found and scrolled to.
fn error_line(words: String, key: String, kit: &Kit) -> El {
    text(words)
        .key(key)
        .role("status")
        .font(kit.ty.small)
        .color(kit.c.danger.fg)
        .wrap()
}

/// A field's column: its label, its input, and beneath it the error at fault, else its help.
fn field_column(
    label_words: &str,
    input: El,
    error: Option<(String, String)>,
    help: Option<El>,
    kit: &Kit,
) -> El {
    let mut column = col()
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(label(label_words, kit))
        .child(input);
    match (error, help) {
        (Some((words, key)), _) => column = column.child(error_line(words, key, kit)),
        (None, Some(help)) => column = column.child(help),
        (None, None) => {}
    }
    column
}

/// A field of the form: `which`, read from `edit`, marked invalid where `invalid`.
fn form_input(
    edit: &TextEdit,
    which: FormEdit,
    words: &str,
    placeholder: &str,
    invalid: bool,
) -> TextInput {
    TextInput::new(edit)
        .label(words.to_owned())
        .placeholder(placeholder.to_owned())
        .width(None)
        .invalid(invalid)
        .on_edit(move |window: &mut Window| window.settings.providers.form_edit(which))
        .on_change(|window: &mut Window, _| window.manual_form_edited())
}

/// The form: its fields scrolled in a centred column over its own footer.
pub(crate) fn body(window: &Window, kit: &Kit, geometry: Geometry) -> El {
    let c = &kit.c;
    let total = geometry.body_height + FOOTER_HEIGHT;
    let Some(form) = window.settings.providers.manual.as_ref() else {
        return col().key(SUBVIEW_KEY).w_full().h(total);
    };
    let scroll_height = (total - FORM_FOOTER_HEIGHT).max(0.0);
    col().key(SUBVIEW_KEY).w_full().h(total).min_h(0.0).child(
        col()
            .key(FORM_KEY)
            .role("form")
            .label(window.settings.providers.subview.title())
            .w_full()
            .h(total)
            .min_h(0.0)
            .fill(c.bg_base)
            .child(
                col()
                    .key(SCROLL_KEY)
                    .w_full()
                    .grow(1.0)
                    .shrink()
                    .min_h(0.0)
                    // A grown viewport's own bound: a `max_h` alone collapses it to 0 pt in Rune.
                    .h(scroll_height)
                    .items_center()
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(fields(window, form, geometry.narrow, kit)),
            )
            .child(form_footer(form, kit)),
    )
}

/// Every field of the form, in the order a reader fills them.
fn fields(window: &Window, form: &ManualForm, narrow: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut fields = col()
        .key(FIELDS_KEY)
        .w_full()
        .max_w(FORM_MAX_WIDTH)
        .px(20.0)
        .py(16.0)
        .gap(16.0)
        .min_w(0.0);
    if let Some(failure) = &form.failure {
        let words = if failure.is_conflict() {
            format!("Couldn't save it now. {}", failure.message)
        } else {
            format!("Couldn't save it. {}", failure.message)
        };
        fields = fields.child(
            row()
                .key(BANNER_KEY)
                .w_full()
                .px(12.0)
                .py(9.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.md)
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text(words)
                        .role("status")
                        .live_region(LiveRegion::Polite)
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    let locked = form.editing.is_some();
    let id_error = form
        .error(ManualField::Id, None)
        .map(|words| (words, error_key(ManualField::Id, None)));
    let mut id_input = form_input(
        &form.id,
        FormEdit::Id,
        "ID",
        "my-provider",
        id_error.is_some(),
    )
    .text_style(kit.ty.mono)
    .read_only(locked);
    if locked {
        id_input = id_input.trailing(
            el().key(ID_LOCK_KEY)
                .label("Locked")
                .child(icon(kit.glyph.lock, 13.0).color(c.icon_faint))
                .pr(8.0),
        );
    }
    let overrides = (!locked)
        .then(|| {
            provider_management::manual_would_override(
                window.settings.providers.inventory.as_ref(),
                &form.id.text,
            )
        })
        .flatten();
    let id_help = match overrides {
        Some(overrides) => format!("{overrides} while this definition stands."),
        None if locked => "An ID can't change once it is saved.".to_owned(),
        None => "Lowercase letters, digits, - and _.".to_owned(),
    };
    let id_column = field_column(
        "ID",
        id_input.build(kit).key(ID_KEY),
        id_error,
        Some(hint(id_help, kit).key(ID_HINT_KEY)),
        kit,
    );
    let name_column = field_column(
        "Display name",
        form_input(
            &form.display_name,
            FormEdit::DisplayName,
            "Display name",
            "Optional",
            false,
        )
        .build(kit)
        .key(NAME_KEY),
        None,
        Some(hint(
            "What the providers list and the model picker call it.",
            kit,
        )),
        kit,
    );
    fields = if narrow {
        fields.child(id_column).child(name_column)
    } else {
        fields.child(
            row()
                .w_full()
                .gap(12.0)
                .child(col().grow(1.0).shrink().min_w(0.0).child(id_column))
                .child(col().grow(1.0).shrink().min_w(0.0).child(name_column)),
        )
    };

    let command_error = form
        .error(ManualField::Command, None)
        .map(|words| (words, error_key(ManualField::Command, None)));
    fields = fields.child(field_column(
        "Command",
        form_input(
            &form.command,
            FormEdit::Command,
            "Command",
            "/usr/local/bin/my-provider",
            command_error.is_some(),
        )
        .text_style(kit.ty.mono)
        .build(kit)
        .key(COMMAND_KEY),
        command_error,
        Some(hint(
            "An absolute path, one starting with ~, or a name found on PATH.",
            kit,
        )),
        kit,
    ));
    fields = fields.child(arguments(form, kit));
    fields.child(environment(form, narrow, kit))
}

/// A section's head: its title, a muted note, and its actions at the end.
fn section_head(title: &str, note: Option<&str>, actions: Vec<El>, kit: &Kit) -> El {
    let mut head = row().w_full().gap(8.0).center_y().child(
        text(title.to_owned())
            .font(kit.ty.ui_medium)
            .color(kit.c.text_base),
    );
    if let Some(note) = note {
        head = head.child(
            text(note.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_faint),
        );
    }
    head = head.child(el().grow(1.0));
    for action in actions {
        head = head.child(action);
    }
    head
}

/// What removes a row of a list field, through the form's command.
fn remove_button(words: String, subject: ProvidersSubject, key: String, kit: &Kit) -> El {
    IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(words)
        .on_press_tx(runs_on(SemanticCommandId::ManualFormRemoveRow, subject))
        .build(kit)
        .key(key)
}

/// The arguments, one to a row, each removable, with "+ Add argument".
fn arguments(form: &ManualForm, kit: &Kit) -> El {
    let c = &kit.c;
    let add = Button::new("+ Add argument")
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press_tx(|window: &mut Window, tx: &mut Tx| {
            if let Some(form) = window.manual_form_mut() {
                form.args.push(TextEdit::default());
                let row = form.args.len() - 1;
                tx.focus_when_shown(format!("{}/input", argument_key(row)), false);
            }
        })
        .build(kit)
        .key(ADD_ARGUMENT_KEY);
    let mut section = col()
        .role("group")
        .label("Arguments")
        .w_full()
        .gap(6.0)
        .child(section_head("Arguments", None, vec![add], kit));
    if form.args.is_empty() {
        section = section.child(hint(
            "None. Each argument takes a row of its own, with no shell quoting.",
            kit,
        ));
    }
    for (index, arg) in form.args.iter().enumerate() {
        let error = form.error(ManualField::Arguments, Some(index));
        let line = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                text(format!("{}.", index + 1))
                    .font(kit.ty.mono)
                    .color(c.text_faint)
                    .w(22.0),
            )
            .child(
                form_input(
                    arg,
                    FormEdit::Argument(index),
                    &format!("Argument {}", index + 1),
                    "--acp",
                    error.is_some(),
                )
                .text_style(kit.ty.mono)
                .build(kit)
                .key(argument_key(index))
                .grow(1.0)
                .shrink()
                .min_w(0.0),
            )
            .child(remove_button(
                format!("Remove argument {}", index + 1),
                ProvidersSubject::Argument(index),
                remove_argument_key(index),
                kit,
            ));
        section = section.child(line);
        if let Some(words) = error {
            section = section.child(
                error_line(words, error_key(ManualField::Arguments, Some(index)), kit).pl(28.0),
            );
        }
    }
    section
}

/// The environment, one variable to a row, each value masked until revealed, with "Reveal all" and "+ Add variable".
fn environment(form: &ManualForm, narrow: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut actions = Vec::new();
    if !form.env.is_empty() {
        actions.push(
            Button::new(if form.all_revealed() {
                "Hide all"
            } else {
                "Reveal all"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press_tx(runs(SemanticCommandId::ManualFormRevealToggle))
            .build(kit)
            .key(REVEAL_ALL_KEY),
        );
    }
    actions.push(
        Button::new("+ Add variable")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press_tx(|window: &mut Window, tx: &mut Tx| {
                if let Some(form) = window.manual_form_mut() {
                    form.env.push(VariableRow::new("", ""));
                    let row = form.env.len() - 1;
                    tx.focus_when_shown(format!("{}/input", variable_name_key(row)), false);
                }
            })
            .build(kit)
            .key(ADD_VARIABLE_KEY),
    );
    let mut section = col()
        .role("group")
        .label("Environment")
        .w_full()
        .gap(6.0)
        .child(section_head(
            "Environment",
            (!narrow).then_some("values hidden until revealed"),
            actions,
            kit,
        ));
    if form.env.is_empty() {
        section = section.child(hint(
            "None. Variables set here reach this provider alone and are kept in your Shaman settings.",
            kit,
        ));
    }
    if let Some(words) = form.error(ManualField::Environment, None) {
        section = section.child(error_line(
            words,
            error_key(ManualField::Environment, None),
            kit,
        ));
    }
    for (index, variable) in form.env.iter().enumerate() {
        let error = form.error(ManualField::Environment, Some(index));
        let revealed = variable.revealed;
        let eye = IconButton::new(if revealed {
            kit.glyph.eye_off
        } else {
            kit.glyph.eye
        })
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(if revealed {
            format!("Hide value {}", index + 1)
        } else {
            format!("Reveal value {}", index + 1)
        })
        .on_press_tx(runs_on(
            SemanticCommandId::ManualFormRevealToggle,
            ProvidersSubject::Variable(index),
        ))
        .build(kit)
        .key(reveal_key(index));
        let line = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                form_input(
                    &variable.name,
                    FormEdit::VariableName(index),
                    &format!("Variable {} name", index + 1),
                    "NAME",
                    error.is_some(),
                )
                .text_style(kit.ty.mono)
                .width(Some(if narrow { 120.0 } else { 176.0 }))
                .build(kit)
                .key(variable_name_key(index)),
            )
            .child(text("=").font(kit.ty.mono).color(c.text_faint))
            .child(
                form_input(
                    &variable.value,
                    FormEdit::VariableValue(index),
                    &format!("Variable {} value", index + 1),
                    "value",
                    error.is_some(),
                )
                .text_style(kit.ty.mono)
                .secure()
                .revealed(revealed)
                .trailing(eye)
                .build(kit)
                .key(variable_value_key(index))
                .grow(1.0)
                .shrink()
                .min_w(0.0),
            )
            .child(remove_button(
                format!("Remove variable {}", index + 1),
                ProvidersSubject::Variable(index),
                remove_variable_key(index),
                kit,
            ));
        section = section.child(line);
        if let Some(words) = error {
            section = section.child(error_line(
                words,
                error_key(ManualField::Environment, Some(index)),
                kit,
            ));
        }
    }
    section
}

/// The form's footer: "Cancel" and the save button, spinning while the save is in flight.
fn form_footer(form: &ManualForm, kit: &Kit) -> El {
    let save = if form.saving.is_some() {
        busy_button("Saving…", ControlSize::Regular, kit)
    } else {
        Button::new(if form.editing.is_some() {
            "Save changes"
        } else {
            "Add provider"
        })
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Regular)
        .on_press_tx(runs(SemanticCommandId::ManualFormSave))
        .build(kit)
    };
    row()
        .w_full()
        .h(FORM_FOOTER_HEIGHT)
        .px(20.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base)
        .child(el().grow(1.0))
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press_tx(runs(SemanticCommandId::ManualFormCancel))
                .build(kit)
                .key(CANCEL_KEY),
        )
        .child(save.key(SAVE_KEY))
}
