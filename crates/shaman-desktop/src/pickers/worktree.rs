//! The Worktree Selector dialog and its linked-Worktree removal confirmation preview.

use rune::{Cursor, El, Key, KeyEvent, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner};
use shaman_client_model::chord::{Chord as ModelChord, Key as ModelKey, Modifiers};
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::DirectoryBrowserProvenance;
use shaman_client_model::worktree_picker::{
    CheckoutRemovalReading, WorktreePickerRow, WorktreeRowReading,
};

use super::{
    DIALOG_MAX_HEIGHT, DIALOG_WIDTH, DialogFrame, badge, bare, chord, dialog, list_step, sync_edit,
};
use crate::chords::{bare_chord, button_label_with_key, format_chord};
use crate::icons;
use crate::window::Window;

/// What the Worktree Selector dialog is titled on the Landing.
pub(crate) const TITLE: &str = "Choose worktree";

/// What the Move Picker dialog is titled when moving an open Session.
pub(crate) const MOVE_TITLE: &str = "Move session";

/// What the Move Picker's two destination-switching rows read.
pub(crate) const ANOTHER_WORKSPACE: &str = "Another workspace…";
pub(crate) const BROWSE: &str = "Browse…";

/// What the row checking a pull request out reads, beneath the new Worktree.
pub(crate) const CHECK_OUT_PULL_REQUEST: &str = "Checkout pull request…";

/// Confirmation button labels for removing a linked Worktree.
pub(crate) const REMOVE: &str = "Remove";
pub(crate) const FORCE_REMOVE: &str = "Force remove";
pub(crate) const CANCEL: &str = "Cancel";

/// Draws the Worktree Selector (or its removal confirmation preview while active) into `layer`.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let picker = window.model.worktree_picker();
    let outlook = window.model.outlook().remote_name();
    let unreachable = window.model.outlook_is_unreachable();
    let banner = crate::unreachable::dialog_banner(window, "worktree-picker", kit);
    let c = &kit.c;

    if let Some(preview) = &picker.removal {
        let paths = window
            .model
            .checkouts_and_paths()
            .paths_for(window.model.outlook());
        let reading = CheckoutRemovalReading::of(
            preview,
            window.model.outlook(),
            paths.as_ref(),
            picker.loading,
        );
        let mut facts = col()
            .key("worktree-removal-preview")
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .focusable(true)
            .autofocus()
            .child(
                text(reading.heading)
                    .key("worktree-removal-heading")
                    .font(kit.ty.ui_medium)
                    .color(c.text_base)
                    .wrap(),
            )
            .child(
                text(reading.location)
                    .key("worktree-removal-location")
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            )
            .child(
                text(reading.sessions)
                    .key("worktree-removal-sessions")
                    .font(kit.ty.small)
                    .color(c.text_base)
                    .wrap(),
            );
        if let Some(pending) = reading.pending_moves {
            facts = facts.child(
                text(pending)
                    .key("worktree-removal-pending-moves")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }
        facts = facts.child(
            text(reading.files)
                .key("worktree-removal-files")
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap(),
        );
        if let Some(warning) = reading.ignored_warning {
            facts = facts.child(
                text(warning)
                    .key("worktree-removal-ignored-warning")
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap(),
            );
        }
        if let Some(lock) = reading.lock {
            facts = facts.child(
                text(lock)
                    .key("worktree-removal-lock")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }
        if let Some(submodules) = reading.submodules_warning {
            facts = facts.child(
                text(submodules)
                    .key("worktree-removal-submodules-warning")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }
        facts = facts.child(
            text(reading.branch)
                .key("worktree-removal-branch")
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        );
        if let Some(blocked) = reading.blocked {
            facts = facts.child(
                text(blocked)
                    .key("worktree-removal-blocked")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }
        if reading.removing {
            facts = facts.child(
                row()
                    .key("worktree-removal-removing")
                    .gap(8.0)
                    .center_y()
                    .child(Spinner::new().size(13.0).build(kit))
                    .child(text("Removing…").font(kit.ty.small).color(c.text_muted)),
            );
        }
        if let Some(error) = &picker.error {
            facts = facts.child(
                text(error.clone())
                    .key("worktree-picker-error")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap(),
            );
        }

        let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
        let remove_hint = format_chord(window.platform, ModelChord::primary('d'));
        let force_hint = format_chord(
            window.platform,
            ModelChord::new(
                ModelKey::Char('d'),
                Modifiers::PRIMARY.union(Modifiers::SHIFT),
            ),
        );
        let footer = row()
            .key("worktree-removal-footer")
            .w_full()
            .px(16.0)
            .py(12.0)
            .gap(8.0)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
            .child(el().grow(1.0))
            .child(
                Button::new(CANCEL)
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Small)
                    .disabled(reading.removing)
                    .label_with(button_label_with_key(CANCEL, esc_hint))
                    .on_press(Window::cancel_worktree_removal)
                    .build(kit)
                    .key("worktree-removal-cancel"),
            )
            .child(
                Button::new(FORCE_REMOVE)
                    .variant(if reading.requires_force {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Outline
                    })
                    .control_size(ControlSize::Small)
                    .disabled(!reading.can_force_remove || unreachable)
                    .label_with(button_label_with_key(FORCE_REMOVE, force_hint))
                    .on_press(|window: &mut Window| window.confirm_worktree_removal(true))
                    .build(kit)
                    .key("worktree-removal-force"),
            )
            .child(
                Button::new(REMOVE)
                    .variant(ButtonVariant::Danger)
                    .control_size(ControlSize::Small)
                    .disabled(!reading.can_remove || unreachable)
                    .label_with(button_label_with_key(REMOVE, remove_hint))
                    .on_press(|window: &mut Window| window.confirm_worktree_removal(false))
                    .build(kit)
                    .key("worktree-removal-remove"),
            );

        dialog(
            DialogFrame {
                prefix: "worktree-picker",
                platform: window.platform,
                title: TITLE,
                outlook,
                banner,
                max_width: DIALOG_WIDTH,
                max_height: DIALOG_MAX_HEIGHT,
                height: None,
                dismiss_disabled: reading.removing,
                dismiss: |w, _| w.cancel_worktree_removal(),
                key_preview: Some(removal_key),
                body: vec![facts],
                footer: Some(footer),
            },
            kit,
            layer,
        );
        return;
    }

    let mut body = Vec::new();
    if let Some(heading) =
        picker.current_heading(window.model.outlook(), window.model.checkouts_and_paths())
    {
        body.push(
            row()
                .key("worktree-picker-current")
                .w_full()
                .px(14.0)
                .py(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(
                    text(heading)
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .truncate()
                        .min_w(0.0),
                ),
        );
    }

    if let Some(error) = &picker.error {
        body.push(
            row()
                .key("worktree-picker-error")
                .w_full()
                .px(14.0)
                .py(8.0)
                .fill(c.danger.bg)
                .child(
                    text(error.clone())
                        .font(kit.ty.small)
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }

    let content = if picker.loading && picker.context.is_none() {
        row()
            .key("worktree-picker-loading")
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .center_y()
            .child(Spinner::new().size(14.0).build(kit))
            .child(
                text("Loading worktrees…")
                    .font(kit.ty.small)
                    .color(c.text_muted),
            )
    } else {
        let rows = picker.rows(window.model.outlook(), window.model.checkouts_and_paths());
        let offers_removal = picker.offers_removal();
        let mut list = col().w_full().py(4.0).gap(2.0);
        for (index, item) in rows.into_iter().enumerate() {
            let selected = index == picker.selected;
            match item {
                WorktreeRowReading::PullRequest => {
                    let mut line = row()
                        .key("worktree-picker-pull-request")
                        .role("option")
                        .label(CHECK_OUT_PULL_REQUEST)
                        .disabled(unreachable)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .child(
                            rune::icon(&crate::pr::parts::PR_ICON, 14.0)
                                .color(c.icon_muted)
                                .a11y_hidden(),
                        )
                        .child(
                            text(CHECK_OUT_PULL_REQUEST)
                                .key("worktree-picker-pull-request-label")
                                .font(kit.ty.ui_medium)
                                .color(if unreachable {
                                    c.text_muted
                                } else {
                                    c.text_base
                                }),
                        );
                    if !unreachable {
                        line = line.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window.model.worktree_picker_mut().select_index(index);
                                window.activate_worktree_picker_selection();
                            },
                        );
                    }
                    if selected {
                        line = line.fill(c.layer_02);
                    }
                    list = list.child(line);
                }
                WorktreeRowReading::New { available, label } => {
                    let mut line = row()
                        .key("worktree-picker-new")
                        .role("option")
                        .label(label.clone())
                        .disabled(unreachable)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .child(icons::glyph(shaman_icons::WORKTREE, 14.0, c.icon_muted))
                        .child(
                            text(label)
                                .key("worktree-picker-new-label")
                                .font(kit.ty.ui_medium)
                                .color(if available && !unreachable {
                                    c.text_base
                                } else {
                                    c.text_muted
                                }),
                        );
                    if !unreachable {
                        line = line.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window.model.worktree_picker_mut().select_index(index);
                                window.activate_worktree_picker_selection();
                            },
                        );
                    }
                    if selected {
                        line = line.fill(c.layer_02);
                    }
                    list = list.child(line);
                }
                WorktreeRowReading::Checkout {
                    current,
                    linked,
                    glyph,
                    state,
                    location,
                    ..
                } => {
                    let key = format!("worktree-picker-row-{index}");
                    let glyph = glyph.unwrap_or(shaman_icons::WORKTREE);
                    let primary_text = state
                        .map(|label| label.text().to_owned())
                        .unwrap_or_else(|| location.clone());
                    let removable = linked && offers_removal;
                    let mut line = row()
                        .key(key.clone())
                        .role("option")
                        .label(primary_text.clone())
                        .disabled(unreachable)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .child(icons::glyph(glyph, 14.0, c.icon_muted))
                        .child(
                            text(primary_text.clone())
                                .key(format!("{key}-state"))
                                .font(kit.ty.ui_medium)
                                .color(if unreachable {
                                    c.text_muted
                                } else {
                                    c.text_base
                                })
                                .truncate()
                                .min_w(0.0),
                        );
                    if !unreachable {
                        line = line.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window.model.worktree_picker_mut().select_index(index);
                                window.activate_worktree_picker_selection();
                            },
                        );
                    }
                    if selected {
                        line = line.fill(c.layer_02);
                    }
                    if primary_text != location {
                        line = line.child(
                            text(location)
                                .key(format!("{key}-location"))
                                .font(kit.ty.small)
                                .color(c.text_muted)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        );
                    } else {
                        line = line.child(el().grow(1.0));
                    }
                    if current {
                        line =
                            line.child(badge("current", false, kit).key(format!("{key}-current")));
                    }
                    if removable {
                        line = line.child(
                            Button::new(REMOVE)
                                .variant(ButtonVariant::Ghost)
                                .control_size(ControlSize::Small)
                                .disabled(unreachable)
                                .on_press(move |window: &mut Window| {
                                    window.model.worktree_picker_mut().select_index(index);
                                    window.request_worktree_removal_preview();
                                })
                                .build(kit)
                                .key(format!("{key}-remove"))
                                .preserve_focus_on_press(true),
                        );
                    }
                    list = list.child(line);
                }
                WorktreeRowReading::AnotherWorkspace => {
                    let mut line = row()
                        .key("worktree-picker-another-workspace")
                        .role("option")
                        .label(ANOTHER_WORKSPACE)
                        .disabled(unreachable)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .child(icons::glyph(shaman_icons::FOLDER, 14.0, c.icon_muted))
                        .child(
                            text(ANOTHER_WORKSPACE)
                                .key("worktree-picker-another-workspace-label")
                                .font(kit.ty.ui_medium)
                                .color(if unreachable {
                                    c.text_muted
                                } else {
                                    c.text_base
                                }),
                        );
                    if !unreachable {
                        line = line.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window.model.worktree_picker_mut().select_index(index);
                                window.activate_worktree_picker_selection();
                            },
                        );
                    }
                    if selected {
                        line = line.fill(c.layer_02);
                    }
                    list = list.child(line);
                }
                WorktreeRowReading::Browse => {
                    let mut line = row()
                        .key("worktree-picker-browse")
                        .role("option")
                        .label(BROWSE)
                        .disabled(unreachable)
                        .w_full()
                        .px(12.0)
                        .py(8.0)
                        .gap(8.0)
                        .center_y()
                        .radius(6.0)
                        .preserve_focus_on_press(true)
                        .child(icons::glyph(shaman_icons::FOLDER, 14.0, c.icon_muted))
                        .child(
                            text(BROWSE)
                                .key("worktree-picker-browse-label")
                                .font(kit.ty.ui_medium)
                                .color(if unreachable {
                                    c.text_muted
                                } else {
                                    c.text_base
                                }),
                        );
                    if !unreachable {
                        line = line.hover_fill(c.hover).cursor(Cursor::Pointer).on_press(
                            move |window: &mut Window| {
                                window.model.worktree_picker_mut().select_index(index);
                                window.activate_worktree_picker_selection();
                            },
                        );
                    }
                    if selected {
                        line = line.fill(c.layer_02);
                    }
                    list = list.child(line);
                }
            }
        }
        list
    };

    body.push(
        col()
            .key("worktree-picker-list")
            .role("listbox")
            .focusable(true)
            .autofocus()
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .px(6.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(content),
    );

    let title = if picker.is_moving() {
        MOVE_TITLE
    } else {
        TITLE
    };

    dialog(
        DialogFrame {
            prefix: "worktree-picker",
            platform: window.platform,
            title,
            outlook,
            banner,
            max_width: DIALOG_WIDTH,
            max_height: DIALOG_MAX_HEIGHT,
            height: Some(400.0),
            dismiss_disabled: false,
            dismiss: |w, _| w.escape_worktree_picker(),
            key_preview: Some(list_key),
            body,
            footer: None,
        },
        kit,
        layer,
    );
}

/// Keys while the Worktree Selector (or Move Picker) list holds focus.
fn list_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        window.escape_worktree_picker();
        return true;
    }
    if let Some(delta) = list_step(window.platform, ev) {
        window.model.worktree_picker_mut().move_by(delta);
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        window.activate_worktree_picker_selection();
        return true;
    }
    if window.model.worktree_picker().offers_removal()
        && (chord(window, ev, "mod+shift+d") || chord(window, ev, "mod+d"))
    {
        window.request_worktree_removal_preview();
        return true;
    }
    false
}

/// Keys while the removal confirmation preview stands in the Worktree Selector dialog.
fn removal_key(window: &mut Window, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let loading = window.model.worktree_picker().loading;
    if ev.key == Key::Escape {
        if !loading {
            window.cancel_worktree_removal();
        }
        return true;
    }
    if loading {
        return ev.key == Key::Enter;
    }
    if chord(window, ev, "mod+shift+d") {
        window.confirm_worktree_removal(true);
        return true;
    }
    if chord(window, ev, "mod+d") || (ev.key == Key::Enter && bare(ev.mods)) {
        window.confirm_worktree_removal(false);
        return true;
    }
    false
}

impl Window {
    /// Activates the currently highlighted row in the Worktree Selector or Move Picker.
    pub(super) fn activate_worktree_picker_selection(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let Some(purpose) = self.model.worktree_picker().purpose().cloned() else {
            return;
        };
        match self.model.worktree_picker().selected_row() {
            Some(WorktreePickerRow::Worktree(choice)) => match purpose {
                DestinationPurpose::Landing => self.land_in_worktree(choice),
                DestinationPurpose::Move { session } => self.move_to_worktree(session, choice),
            },
            Some(WorktreePickerRow::AnotherWorkspace) => self.open_move_workspace_picker(purpose),
            Some(WorktreePickerRow::Browse) => {
                self.open_directory_browser(DirectoryBrowserProvenance::FromMovePicker(purpose));
            }
            Some(WorktreePickerRow::PullRequest) => self.open_pull_request_checkout(None),
            None => {}
        }
    }

    /// Dismisses the Worktree Selector or Move Picker one step at a time: cancels a removal preview, or withdraws a
    /// bare-repository Worktree question back to the Workspace Picker or Directory Browser, or closes the dialog back
    /// to the composer.
    pub(crate) fn escape_worktree_picker(&mut self) {
        if self.model.worktree_picker_mut().cancel_removal() {
            return;
        }
        if self.model.worktree_picker_mut().withdraw_question() {
            if self.model.directory_browser().is_open() {
                let field = self.model.directory_browser().field().to_owned();
                sync_edit(&mut self.pickers.browser_path, &field);
                self.pickers.browser_path.focused = true;
            } else {
                self.model.workspace_picker_mut().step_back();
                let query = self.model.workspace_picker().query().to_owned();
                sync_edit(&mut self.pickers.workspace_search, &query);
                self.pickers.workspace_search.focused = true;
            }
            return;
        }
        self.close_pickers_and_focus_composer();
    }

    /// Requests a removal preview for the highlighted linked Worktree.
    pub(crate) fn request_worktree_removal_preview(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        if let Some(ask) = self
            .model
            .worktree_picker_mut()
            .request_preview_for_selected()
        {
            self.dispatch_worktree_removal(ask);
        }
    }

    /// Confirms removal of the previewed linked Worktree (ordinary or forced).
    pub(crate) fn confirm_worktree_removal(&mut self, force: bool) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let force_hint = format!(
            " ({})",
            format_chord(
                self.platform,
                ModelChord::new(
                    ModelKey::Char('d'),
                    Modifiers::PRIMARY.union(Modifiers::SHIFT)
                ),
            )
        );
        if let Some(ask) = self
            .model
            .worktree_picker_mut()
            .request_removal(force, &force_hint)
        {
            self.dispatch_worktree_removal(ask);
        }
    }

    /// Cancels the removal confirmation preview and returns to the Worktree list.
    pub(crate) fn cancel_worktree_removal(&mut self) {
        self.model.worktree_picker_mut().cancel_removal();
    }
}
