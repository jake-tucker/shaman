//! The form defining an ACP Provider by hand (spec #919, Slice G): the Providers tab's subview writing a new
//! definition, or editing one the user wrote, through the Server's `PUT /v1/providers/manual/{id}`.
//!
//! It is one centred column, scrolled where it outgrows the sheet: the ID, slug-checked as it is typed and locked once
//! the definition exists; the display name; the command; the arguments one to a row; and the environment one variable
//! to a row, each value masked until the reader reveals it, row by row or all at once. Saving judges the draft as the
//! Server judges one ([`provider_management::ManualDraft`]) and says what is wrong beneath the field at fault; what
//! the Server refuses (a `409 Conflict` among it) stands in a banner over the form.
//!
//! The values of `acp.env` are the user's secrets (ADR-0043): each is held in a secure `TextEdit`, which Rune wipes as
//! it is dropped and which tells no value where it is formatted for debugging, and the form's own `Debug` names the
//! variables alone.

use std::fmt;

use rune::{El, LiveRegion, ScrollSpec, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Spinner, TextInput,
};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::provider_management::{
    self, ManualDraft, ManualDraftRefusal, ManualField,
};
use shaman_protocol::{ManualAcpProvider, ManualAcpProviderSaved, ProviderId};

use super::{FOOTER_HEIGHT, Geometry, SUBVIEW_KEY, providers_ask, runs};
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
    fn new(name: &str, value: &str) -> Self {
        let mut secret = TextEdit::default();
        secret.set_secure(true);
        secret.replace_text(value);
        Self {
            name: TextEdit::new(name),
            value: secret,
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

impl fmt::Debug for VariableRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("VariableRow")
            .field("name", &self.name.text)
            .field("revealed", &self.revealed)
            .finish_non_exhaustive()
    }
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
            refusal: None,
            saving: None,
            failure: None,
        }
    }

    /// The draft the form holds, as the shared model judges one: each variable one `KEY=VALUE` row, a row left empty
    /// none at all.
    fn draft(&self) -> ManualDraft {
        ManualDraft {
            id: self.id.text.clone(),
            display_name: self.display_name.text.clone(),
            command: self.command.text.clone(),
            args: self.args.iter().map(|arg| arg.text.clone()).collect(),
            env: self
                .env
                .iter()
                .map(|row| {
                    if row.is_empty() {
                        String::new()
                    } else {
                        format!("{}={}", row.name.text, row.value.text)
                    }
                })
                .collect(),
        }
    }

    /// Why a variable's name makes no `KEY=VALUE` row: one left out beside a value, or one holding `=`, which would
    /// split the row in the wrong place.
    fn name_refusal(&self) -> Option<ManualDraftRefusal> {
        self.env.iter().enumerate().find_map(|(row, variable)| {
            let name = &variable.name.text;
            let message = if name.is_empty() && !variable.value.text.is_empty() {
                "Name this variable"
            } else if name.contains('=') {
                "A variable's name can't hold \"=\""
            } else {
                return None;
            };
            Some(ManualDraftRefusal {
                field: ManualField::Environment,
                row: Some(row),
                message: message.to_owned(),
            })
        })
    }

    /// The Provider and definition the form makes, or why it makes none.
    fn definition(&self) -> Result<(ProviderId, ManualAcpProvider), ManualDraftRefusal> {
        if let Some(refusal) = self.name_refusal() {
            return Err(refusal);
        }
        self.draft().definition()
    }

    /// Why the ID typed is no usable one, said as it is typed: none for an empty one, which saving refuses.
    fn live_id_refusal(&self) -> Option<String> {
        if self.editing.is_some() {
            return None;
        }
        let id = self.id.text.trim();
        if id.is_empty() {
            return None;
        }
        ProviderId::acp_refusal(id).map(|refusal| format!("Not a usable ID: {refusal}"))
    }

    /// The error shown beneath `field`, or one row of it.
    fn error(&self, field: ManualField, row: Option<usize>) -> Option<String> {
        if field == ManualField::Id
            && let Some(live) = self.live_id_refusal()
        {
            return (row.is_none()).then_some(live);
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
        self.refusal = self.definition().err();
    }

    /// Takes `failure` as the Server's answer to the last save, for a scene.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn pose_failure(&mut self, failure: ProviderFailure) {
        self.failure = Some(failure);
    }
}

impl Window {
    /// Opens the form: a new definition, or the one of `editing` the user wrote.
    pub(crate) fn open_manual_form(&mut self, editing: Option<ProviderId>, tx: &mut Tx) {
        let form = match &editing {
            Some(provider) => {
                let Some(definition) = self
                    .settings
                    .providers
                    .inventory
                    .as_ref()
                    .and_then(|inventory| inventory.entry(provider))
                    .and_then(|entry| entry.manual.as_ref())
                else {
                    return;
                };
                ManualForm::editing(provider, definition)
            }
            None => ManualForm::new(),
        };
        self.settings.providers.manual = Some(form);
        self.open_providers_subview(super::ProvidersSubview::ManualForm { editing }, tx);
    }

    /// Answers the form's semantic commands while it is open, answering whether `command` was one of them.
    pub(crate) fn run_manual_form_command(
        &mut self,
        command: SemanticCommandId,
        tx: &mut Tx,
    ) -> bool {
        match command {
            SemanticCommandId::ManualFormRevealToggle => {
                self.toggle_reveal_all();
                true
            }
            SemanticCommandId::ManualFormSave => {
                self.save_manual_form(tx);
                true
            }
            SemanticCommandId::ManualFormCancel => self.leave_providers_subview(tx),
            _ => false,
        }
    }

    fn manual_form_mut(&mut self) -> Option<&mut ManualForm> {
        self.settings.providers.manual.as_mut()
    }

    /// Clears what was said of the draft as it was last saved, now that it is edited.
    fn manual_form_edited(&mut self) {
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
    /// beneath the field at fault.
    pub(crate) fn save_manual_form(&mut self, tx: &mut Tx) {
        let request_id = self.settings.providers.take_request_id();
        let inventory = self.settings.providers.inventory.clone();
        let Some(form) = self.manual_form_mut() else {
            return;
        };
        if form.saving.is_some() {
            return;
        }
        form.failure = None;
        let judged = form.definition().and_then(|(provider, definition)| {
            // A new definition may not take the place of one the user wrote already under its ID.
            let defined_already = form.editing.is_none()
                && inventory
                    .as_ref()
                    .and_then(|inventory| inventory.entry(&provider))
                    .is_some_and(|entry| entry.manual.is_some());
            if defined_already {
                return Err(ManualDraftRefusal {
                    field: ManualField::Id,
                    row: None,
                    message: format!(
                        "You defined {provider} by hand already. Edit it from its details instead."
                    ),
                });
            }
            Ok((provider, definition))
        });
        match judged {
            Ok((provider, definition)) => {
                form.refusal = None;
                form.saving = Some(request_id);
                self.reply(vec![providers_ask(ProvidersRequest::DefineManual {
                    request_id,
                    provider,
                    definition,
                })]);
            }
            Err(refusal) => {
                tx.announce(refusal.message.clone(), LiveRegion::Assertive);
                form.refusal = Some(refusal);
            }
        }
    }

    /// Takes the Server's answer to a save of the form, answering the asks it owes, or none where it was no save in
    /// flight. A save that went through closes the form on the Provider as now hosted, noting what drained.
    pub(crate) fn take_manual_defined(
        &mut self,
        tx: &mut Tx,
        request_id: u64,
        result: Result<Box<ManualAcpProviderSaved>, ProviderFailure>,
    ) -> Option<Vec<Ask>> {
        let form = self
            .settings
            .providers
            .manual
            .as_mut()
            .filter(|form| form.saving == Some(request_id))?;
        form.saving = None;
        match result {
            Ok(saved) => {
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
                Some(self.settings.providers.begin_read().into_iter().collect())
            }
            Err(failure) => {
                // The banner is a live region, which says it.
                form.failure = Some(failure);
                Some(Vec::new())
            }
        }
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

/// The error line beneath a field, keyed so it is found.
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
    help: Option<String>,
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
        (None, Some(help)) => column = column.child(hint(help, kit)),
        (None, None) => {}
    }
    column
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
    let mut id_input = TextInput::new(&form.id)
        .label("ID")
        .placeholder("my-provider")
        .text_style(kit.ty.mono)
        .width(None)
        .read_only(locked)
        .invalid(id_error.is_some())
        .on_edit(|window: &mut Window| {
            &mut window
                .settings
                .providers
                .manual
                .as_mut()
                .expect("the form is open")
                .id
        })
        .on_change(|window: &mut Window, _| window.manual_form_edited());
    if locked {
        id_input = id_input.trailing(
            el().key(ID_LOCK_KEY)
                .label("Locked")
                .child(icon(kit.glyph.lock, 13.0).color(c.icon_faint))
                .pr(8.0),
        );
    }
    let id_help = if locked {
        "An ID can't change once it is saved.".to_owned()
    } else {
        match overridden(window, form) {
            Some(overrides) => overrides,
            None => "Lowercase letters, digits, - and _.".to_owned(),
        }
    };
    let id_column = field_column(
        "ID",
        id_input.build(kit).key(ID_KEY),
        id_error,
        Some(id_help),
        kit,
    );
    let name_column = field_column(
        "Display name",
        TextInput::new(&form.display_name)
            .label("Display name")
            .placeholder("Optional")
            .width(None)
            .on_edit(|window: &mut Window| {
                &mut window
                    .settings
                    .providers
                    .manual
                    .as_mut()
                    .expect("the form is open")
                    .display_name
            })
            .on_change(|window: &mut Window, _| window.manual_form_edited())
            .build(kit)
            .key(NAME_KEY),
        None,
        Some("What the providers list and the model picker call it.".to_owned()),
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
        TextInput::new(&form.command)
            .label("Command")
            .placeholder("/usr/local/bin/my-provider")
            .text_style(kit.ty.mono)
            .width(None)
            .invalid(command_error.is_some())
            .on_edit(|window: &mut Window| {
                &mut window
                    .settings
                    .providers
                    .manual
                    .as_mut()
                    .expect("the form is open")
                    .command
            })
            .on_change(|window: &mut Window, _| window.manual_form_edited())
            .build(kit)
            .key(COMMAND_KEY),
        command_error,
        Some("An absolute path, one starting with ~, or a name found on PATH.".to_owned()),
        kit,
    ));
    fields = fields.child(arguments(form, kit));
    fields.child(environment(form, narrow, kit))
}

/// What a new definition's ID overrides, where something else offers a Provider by it.
fn overridden(window: &Window, form: &ManualForm) -> Option<String> {
    let id = form.id.text.trim();
    if id.is_empty() || ProviderId::acp_refusal(id).is_some() {
        return None;
    }
    let entry = window
        .settings
        .providers
        .inventory
        .as_ref()?
        .entry(&ProviderId::new(id))?;
    (entry.manual.is_none()).then(|| {
        format!(
            "Overrides {} ({}) while this definition stands.",
            entry.display_name,
            provider_management::source_words(entry)
        )
    })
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
    if let Some(words) = form.error(ManualField::Arguments, None) {
        section = section.child(error_line(
            words,
            error_key(ManualField::Arguments, None),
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
                TextInput::new(arg)
                    .label(format!("Argument {}", index + 1))
                    .placeholder("--acp")
                    .text_style(kit.ty.mono)
                    .width(None)
                    .invalid(error.is_some())
                    .on_edit(move |window: &mut Window| {
                        &mut window
                            .settings
                            .providers
                            .manual
                            .as_mut()
                            .expect("the form is open")
                            .args[index]
                    })
                    .on_change(|window: &mut Window, _| window.manual_form_edited())
                    .build(kit)
                    .key(argument_key(index))
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                IconButton::new(kit.glyph.close)
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(format!("Remove argument {}", index + 1))
                    .on_press(move |window: &mut Window| {
                        if let Some(form) = window.manual_form_mut()
                            && index < form.args.len()
                        {
                            form.args.remove(index);
                            form.refusal = None;
                        }
                    })
                    .build(kit)
                    .key(remove_argument_key(index)),
            );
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
        .on_press(move |window: &mut Window| {
            if let Some(row) = window
                .manual_form_mut()
                .and_then(|form| form.env.get_mut(index))
            {
                row.revealed = !row.revealed;
            }
        })
        .build(kit)
        .key(reveal_key(index));
        let line = row()
            .w_full()
            .gap(6.0)
            .center_y()
            .child(
                TextInput::new(&variable.name)
                    .label(format!("Variable {} name", index + 1))
                    .placeholder("NAME")
                    .text_style(kit.ty.mono)
                    .width(Some(if narrow { 120.0 } else { 176.0 }))
                    .invalid(error.is_some())
                    .on_edit(move |window: &mut Window| {
                        &mut window
                            .settings
                            .providers
                            .manual
                            .as_mut()
                            .expect("the form is open")
                            .env[index]
                            .name
                    })
                    .on_change(|window: &mut Window, _| window.manual_form_edited())
                    .build(kit)
                    .key(variable_name_key(index)),
            )
            .child(text("=").font(kit.ty.mono).color(c.text_faint))
            .child(
                TextInput::new(&variable.value)
                    .label(format!("Variable {} value", index + 1))
                    .placeholder("value")
                    .text_style(kit.ty.mono)
                    .width(None)
                    .secure()
                    .revealed(revealed)
                    .trailing(eye)
                    .on_edit(move |window: &mut Window| {
                        &mut window
                            .settings
                            .providers
                            .manual
                            .as_mut()
                            .expect("the form is open")
                            .env[index]
                            .value
                    })
                    .on_change(|window: &mut Window, _| window.manual_form_edited())
                    .build(kit)
                    .key(variable_value_key(index))
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0),
            )
            .child(
                IconButton::new(kit.glyph.close)
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label(format!("Remove variable {}", index + 1))
                    .on_press(move |window: &mut Window| {
                        if let Some(form) = window.manual_form_mut()
                            && index < form.env.len()
                        {
                            form.env.remove(index);
                            form.refusal = None;
                        }
                    })
                    .build(kit)
                    .key(remove_variable_key(index)),
            );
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
    let c = &kit.c;
    let save_words = if form.editing.is_some() {
        "Save changes"
    } else {
        "Add provider"
    };
    let save = if form.saving.is_some() {
        let spinner = Spinner::new().size(12.0).color(c.text_base).build(kit);
        Button::new("Saving…")
            .variant(ButtonVariant::Loading)
            .control_size(ControlSize::Regular)
            .label_with(move |font, ink| {
                row()
                    .gap(6.0)
                    .center_y()
                    .child(spinner)
                    .child(text("Saving…").font(font).color(ink))
            })
            .build(kit)
            .busy(true)
    } else {
        Button::new(save_words)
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
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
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
