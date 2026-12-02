//! The manual ACP form: where the reader defines an ACP Provider by hand, or
//! edits their definition of one, from the settings panel's Providers tab.
//!
//! It lays the definition out field by field — the ID, locked once the
//! Provider is defined; an optional display name; the command; the arguments,
//! one to a row; and the environment, one `KEY=VALUE` to a row — the two
//! lists edited as the list editor edits any list. An environment value is
//! masked until the reader reveals it, since it is often a secret.
//!
//! Saving judges the whole draft as the Server will, saying beside the field
//! what it refuses, and then writes it live through the Server, which says
//! itself what it refuses that only that machine can tell.

use shaman_client_model::provider_management::{
    ManualDraft, ManualDraftRefusal, ManualField, act_failed_words, defined_already, draining_note,
    masked_env_row,
};

use crate::protocol::{ManualAcpProvider, ProviderId, ProviderInventory};

use super::{
    list_editor::{ListEditor, ListEditorView},
    provider_management::{ProviderAsk, ProviderFailure, ProviderManaged, ProviderRequest},
};

/// What the arguments' and environment's rows to add at read before anything
/// is typed.
const ARGUMENT_PLACEHOLDER: &str = "Add an argument";
const ENV_PLACEHOLDER: &str = "Add KEY=VALUE";

/// The row of the form focus stands on: a field, or the Save row at its foot.
/// Inside a list field, the list editor holds which of its rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FormRow {
    Field(ManualField),
    Save,
}

impl FormRow {
    const ALL: [Self; 6] = [
        Self::Field(ManualField::Id),
        Self::Field(ManualField::DisplayName),
        Self::Field(ManualField::Command),
        Self::Field(ManualField::Arguments),
        Self::Field(ManualField::Environment),
        Self::Save,
    ];

    fn place(self) -> usize {
        Self::ALL
            .iter()
            .position(|row| *row == self)
            .expect("every row is in the form")
    }
}

/// The form, open or not.
#[derive(Clone, Debug, Default)]
pub(super) struct ManualForm {
    open: Option<OpenForm>,
}

#[derive(Clone, Debug)]
struct OpenForm {
    /// The Provider whose definition is edited, its ID locked; none while a
    /// new one is defined.
    editing: Option<ProviderId>,
    id: String,
    display_name: String,
    command: String,
    args: ListEditor,
    env: ListEditor,
    focus: FormRow,
    reveal: bool,
    /// What the draft or the Server refused of a field that is no list.
    refusal: Option<(ManualField, String)>,
    /// What the Server refused of the whole definition.
    error: Option<String>,
    saving: Option<ProviderRequest>,
}

/// The form as a frame draws it.
pub(super) struct FormView<'a> {
    pub(super) title: &'static str,
    pub(super) locked_id: bool,
    pub(super) id: &'a str,
    pub(super) display_name: &'a str,
    pub(super) command: &'a str,
    pub(super) args: ListEditorView<'a>,
    /// The environment as shown: masked unless revealed.
    pub(super) env: Vec<String>,
    pub(super) env_view: ListEditorView<'a>,
    pub(super) focus: FormRow,
    pub(super) reveal: bool,
    pub(super) refusal: Option<(ManualField, &'a str)>,
    pub(super) error: Option<&'a str>,
    pub(super) saving: bool,
}

impl ManualForm {
    /// Opens the form on a new definition, every field empty.
    pub(super) fn open_new(&mut self) {
        self.open = Some(OpenForm::new(None, ManualDraft::default()));
    }

    /// Opens the form on the reader's definition of `provider`, its ID locked.
    pub(super) fn open_editing(&mut self, provider: &ProviderId, definition: &ManualAcpProvider) {
        self.open = Some(OpenForm::new(
            Some(provider.clone()),
            ManualDraft::editing(provider, definition),
        ));
        if let Some(form) = &mut self.open {
            form.focus = FormRow::Field(ManualField::DisplayName);
        }
    }

    pub(super) fn close(&mut self) {
        self.open = None;
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn select_previous(&mut self) {
        if let Some(form) = &mut self.open {
            form.move_focus(false);
        }
    }

    pub(super) fn select_next(&mut self) {
        if let Some(form) = &mut self.open {
            form.move_focus(true);
        }
    }

    pub(super) fn insert(&mut self, text: &str) {
        if let Some(form) = &mut self.open {
            form.insert(text);
        }
    }

    pub(super) fn delete_backward(&mut self) {
        if let Some(form) = &mut self.open {
            form.delete_backward();
        }
    }

    /// Removes the focused argument or variable.
    pub(super) fn remove_row(&mut self) {
        if let Some(form) = &mut self.open {
            form.forget_refusals();
            match form.focus {
                FormRow::Field(ManualField::Arguments) => form.args.remove(),
                FormRow::Field(ManualField::Environment) => form.env.remove(),
                _ => {}
            }
        }
    }

    pub(super) fn toggle_reveal(&mut self) {
        if let Some(form) = &mut self.open {
            form.reveal = !form.reveal;
        }
    }

    /// Enter: saves from the Save row, and moves on from any other.
    /// `inventory` says which IDs the user defined by hand already, which a
    /// new definition may not overwrite unseen.
    pub(super) fn enter(&mut self, inventory: Option<&ProviderInventory>) -> Option<Saved> {
        let form = self.open.as_mut()?;
        if form.focus == FormRow::Save {
            return form.save(inventory);
        }
        form.move_focus(true);
        None
    }

    /// Saves the draft from wherever focus stands.
    pub(super) fn save(&mut self, inventory: Option<&ProviderInventory>) -> Option<Saved> {
        self.open.as_mut()?.save(inventory)
    }

    /// Takes what the Server made of the save `request`, where the form
    /// asked it: a definition saved closes the form, answering what the
    /// panel says of it; a refusal is said in the form.
    pub(super) fn settle(
        &mut self,
        request: ProviderRequest,
        result: &Result<ProviderManaged, ProviderFailure>,
    ) -> Option<String> {
        let form = self.open.as_mut()?;
        if form.saving != Some(request) {
            return None;
        }
        form.saving = None;
        match result {
            Ok(ProviderManaged::Defined(saved)) => {
                let name = saved.provider.display_name.clone();
                self.open = None;
                Some(match draining_note(saved.draining_sessions) {
                    Some(note) => format!("Saved {name}. {note}"),
                    None => format!("Saved {name}."),
                })
            }
            Ok(_) => None,
            Err(failure) => {
                form.error = Some(act_failed_words(
                    "save",
                    &failure.message,
                    failure.is_conflict(),
                ));
                None
            }
        }
    }

    pub(super) fn view(&self) -> Option<FormView<'_>> {
        let form = self.open.as_ref()?;
        let env = form
            .env
            .entries()
            .iter()
            .map(|row| {
                if form.reveal {
                    row.clone()
                } else {
                    masked_env_row(row)
                }
            })
            .collect();
        let focus = form.focus;
        fn list_view(editor: &ListEditor, focused: bool) -> ListEditorView<'_> {
            let view = editor.view();
            if focused { view } else { view.without_focus() }
        }
        Some(FormView {
            title: if form.editing.is_some() {
                "Edit manual ACP provider"
            } else {
                "Add manual ACP provider"
            },
            locked_id: form.editing.is_some(),
            id: &form.id,
            display_name: &form.display_name,
            command: &form.command,
            args: list_view(&form.args, focus == FormRow::Field(ManualField::Arguments)),
            env,
            env_view: list_view(&form.env, focus == FormRow::Field(ManualField::Environment)),
            focus: form.focus,
            reveal: form.reveal,
            refusal: form
                .refusal
                .as_ref()
                .map(|(field, message)| (*field, message.as_str())),
            error: form.error.as_deref(),
            saving: form.saving.is_some(),
        })
    }
}

/// A draft the form judged sound and sends, under `request`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Saved {
    pub(super) request: ProviderRequest,
    pub(super) provider: ProviderId,
    pub(super) ask: ProviderAsk,
}

impl OpenForm {
    fn new(editing: Option<ProviderId>, draft: ManualDraft) -> Self {
        Self {
            editing,
            id: draft.id,
            display_name: draft.display_name,
            command: draft.command,
            args: ListEditor::draft(
                ManualField::Arguments.label(),
                ARGUMENT_PLACEHOLDER,
                draft.args,
            ),
            env: ListEditor::draft(ManualField::Environment.label(), ENV_PLACEHOLDER, draft.env),
            focus: FormRow::Field(ManualField::Id),
            reveal: false,
            refusal: None,
            error: None,
            saving: None,
        }
    }

    fn forget_refusals(&mut self) {
        self.refusal = None;
        self.error = None;
        self.args.clear_error();
        self.env.clear_error();
    }

    /// Moves focus a row on or back, walking a list field's rows before
    /// leaving it, and wrapping past either end of the form. A locked ID is
    /// passed over.
    fn move_focus(&mut self, forward: bool) {
        self.forget_refusals();
        let list = match self.focus {
            FormRow::Field(ManualField::Arguments) => Some(&mut self.args),
            FormRow::Field(ManualField::Environment) => Some(&mut self.env),
            _ => None,
        };
        if let Some(list) = list {
            let leaves = if forward {
                list.focuses_addition()
            } else {
                list.focuses_first()
            };
            if !leaves {
                if forward {
                    list.select_next();
                } else {
                    list.select_previous();
                }
                return;
            }
        }
        let rows = FormRow::ALL.len();
        let mut place = self.focus.place();
        loop {
            place = if forward {
                (place + 1) % rows
            } else {
                (place + rows - 1) % rows
            };
            let row = FormRow::ALL[place];
            if row == FormRow::Field(ManualField::Id) && self.editing.is_some() {
                continue;
            }
            self.focus = row;
            break;
        }
        // Arriving in a list from above lands on its first row, and from
        // beneath on the row to add at.
        let entering = match self.focus {
            FormRow::Field(ManualField::Arguments) => Some(&mut self.args),
            FormRow::Field(ManualField::Environment) => Some(&mut self.env),
            _ => None,
        };
        if let Some(list) = entering {
            if forward {
                list.focus_first();
            } else {
                list.focus_addition();
            }
        }
    }

    fn insert(&mut self, text: &str) {
        let typed = text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        if typed.is_empty() {
            return;
        }
        self.forget_refusals();
        match self.focus {
            FormRow::Field(ManualField::Id) if self.editing.is_none() => self.id.push_str(&typed),
            FormRow::Field(ManualField::DisplayName) => self.display_name.push_str(&typed),
            FormRow::Field(ManualField::Command) => self.command.push_str(&typed),
            FormRow::Field(ManualField::Arguments) => self.args.insert(&typed),
            FormRow::Field(ManualField::Environment) => self.env.insert(&typed),
            FormRow::Field(ManualField::Id) | FormRow::Save => {}
        }
    }

    fn delete_backward(&mut self) {
        self.forget_refusals();
        match self.focus {
            FormRow::Field(ManualField::Id) if self.editing.is_none() => {
                self.id.pop();
            }
            FormRow::Field(ManualField::DisplayName) => {
                self.display_name.pop();
            }
            FormRow::Field(ManualField::Command) => {
                self.command.pop();
            }
            FormRow::Field(ManualField::Arguments) => self.args.delete_backward(),
            FormRow::Field(ManualField::Environment) => self.env.delete_backward(),
            FormRow::Field(ManualField::Id) | FormRow::Save => {}
        }
    }

    fn draft(&self) -> ManualDraft {
        ManualDraft {
            id: self
                .editing
                .as_ref()
                .map_or_else(|| self.id.clone(), |provider| provider.as_str().to_owned()),
            display_name: self.display_name.clone(),
            command: self.command.clone(),
            args: self.args.entries().to_vec(),
            env: self.env.entries().to_vec(),
        }
    }

    /// Judges the draft, saying beside its field what it refuses, and sends
    /// it where it is sound. A save already out is not sent again, and a new
    /// definition under an ID the user defined by hand already is refused.
    fn save(&mut self, inventory: Option<&ProviderInventory>) -> Option<Saved> {
        if self.saving.is_some() {
            return None;
        }
        self.forget_refusals();
        let judged = self
            .draft()
            .definition()
            .and_then(|(provider, definition)| {
                match defined_already(inventory, self.editing.as_ref(), &provider) {
                    Some(refusal) => Err(refusal),
                    None => Ok((provider, definition)),
                }
            });
        match judged {
            Ok((provider, definition)) => {
                let request = ProviderRequest::new();
                self.saving = Some(request);
                Some(Saved {
                    request,
                    provider,
                    ask: ProviderAsk::Define(definition),
                })
            }
            Err(refusal) => {
                self.refuse(refusal);
                None
            }
        }
    }

    fn refuse(&mut self, refusal: ManualDraftRefusal) {
        let ManualDraftRefusal {
            field,
            row,
            message,
        } = refusal;
        self.focus = FormRow::Field(field);
        match (field, row) {
            (ManualField::Arguments, Some(row)) => self.args.refuse(row, message),
            (ManualField::Environment, Some(row)) => self.env.refuse(row, message),
            _ => self.refusal = Some((field, message)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form sits inside the Application's state, whose `Debug` may reach
    /// a log, so it tells an environment by how many rows it holds alone.
    #[test]
    fn the_forms_debug_tells_no_env_value() {
        let mut form = ManualForm::default();
        form.open_new();
        for _ in 0..4 {
            form.select_next();
        }
        form.insert("TOKEN=hunter2");
        assert!(
            form.view()
                .is_some_and(|view| view.env == ["TOKEN=••••••••"])
        );
        let told = format!("{form:?}");
        assert!(!told.contains("hunter2"), "{told}");
    }

    /// Saving a new definition under an ID the user defined by hand already
    /// would overwrite that one unseen, so it is refused beside the ID; the
    /// same definition, edited, saves.
    #[test]
    fn a_new_definition_never_overwrites_one_written_already() {
        let definition = ManualAcpProvider {
            display_name: None,
            acp: crate::protocol::AcpLaunch {
                command: "mine".to_owned(),
                args: Vec::new(),
                env: crate::protocol::AcpEnv::default(),
            },
        };
        let mine = ProviderId::new("mine");
        let inventory = ProviderInventory {
            providers: vec![crate::protocol::ProviderInventoryEntry {
                id: mine.clone(),
                display_name: "Mine".to_owned(),
                kind: crate::protocol::ProviderKind::Acp,
                source: crate::protocol::ProviderSource::Manual,
                shadowed: Vec::new(),
                enabled: true,
                availability: crate::protocol::ProviderCatalogStatus::Fresh,
                launch: Some(definition.acp.outline()),
                registry: None,
                manual: Some(definition.clone()),
            }],
        };
        let mut form = ManualForm::default();
        form.open_new();
        form.insert("mine");
        form.select_next();
        form.select_next();
        form.insert("mine");
        assert!(form.save(Some(&inventory)).is_none());
        let view = form.view().expect("the form stays open");
        assert!(
            view.refusal
                .is_some_and(|(field, message)| field == ManualField::Id
                    && message.contains("by hand already")),
            "{:?}",
            view.refusal
        );

        form.open_editing(&mine, &definition);
        assert!(
            form.save(Some(&inventory)).is_some(),
            "editing it rewrites it"
        );
    }
}
