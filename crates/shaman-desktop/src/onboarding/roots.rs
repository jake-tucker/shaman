//! Step 3 of desktop onboarding: **Workspace roots**.
//!
//! Lets the reader add and remove directories where their repositories live (optional), validated
//! against [`WORKSPACE_ROOTS_LIST`], with **Browse…** opening the real Directory Browser dialog
//! (`DirectoryBrowserProvenance::FromOnboarding`) against this machine's own Server. Finishing
//! pins `SettingMutation::WorkspaceRoots` when modified and marks the Server onboarded.

use std::path::PathBuf;

use rune::{El, Key as RuneKey, KeyEvent, Tx, col, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::directory_browser::DirectoryBrowserProvenance;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{SettingMutation, settings::WORKSPACE_ROOTS_LIST};

use crate::composer::bare;
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

pub(crate) const INPUT_KEY: &str = "onboarding-roots-input";
pub(crate) const ADD_KEY: &str = "onboarding-roots-add";
pub(crate) const BROWSE_KEY: &str = "onboarding-roots-browse";
pub(crate) const ERROR_KEY: &str = "onboarding-roots-error";

pub(crate) fn root_row_key(index: usize) -> String {
    format!("onboarding-root-row-{index}")
}

pub(crate) fn root_remove_key(index: usize) -> String {
    format!("onboarding-root-remove-{index}")
}

/// Short summary shown under "Workspace roots" in the left rail.
pub(crate) fn summary(window: &Window) -> String {
    match window.onboarding.roots_draft.len() {
        0 => "None added (optional)".to_owned(),
        1 => window.onboarding.roots_draft[0].clone(),
        n => format!("{n} folders added"),
    }
}

/// Renders Step 3 (Workspace roots) in the right canvas.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let saving = window.onboarding.roots_saving.is_some();

    let input_field = text_input(&window.onboarding.roots_input, kit.ty.body)
        .key(INPUT_KEY)
        .label("Workspace root directory")
        .placeholder("Type a directory path, e.g. ~/Projects", c.text_faint)
        .color(if saving { c.text_muted } else { c.text_base })
        .read_only(saving)
        .w_full()
        .min_w(0.0)
        .on_edit(|w: &mut Window| &mut w.onboarding.roots_input)
        .on_input_key(roots_input_key);

    let add_bar = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            row()
                .grow(1.0)
                .min_w(0.0)
                .px(12.0)
                .py(8.0)
                .radius(8.0)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(input_field),
        )
        .child(
            Button::new("Add folder")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .disabled(saving)
                .on_press(Window::onboarding_add_root_from_input)
                .build(kit)
                .key(ADD_KEY),
        )
        .child(
            Button::new("Browse…")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .disabled(saving)
                .on_press(Window::onboarding_browse_root)
                .build(kit)
                .key(BROWSE_KEY),
        );

    let mut wrap = col().w_full().gap(14.0).child(add_bar);

    if let Some(error) = window
        .onboarding
        .roots_input_error
        .as_ref()
        .or(window.onboarding.roots_error.as_ref())
    {
        wrap = wrap.child(super::notice_banner(error.clone(), true, kit).key(ERROR_KEY));
    }

    if window.onboarding.roots_draft.is_empty() {
        wrap = wrap.child(
            col()
                .w_full()
                .padding(28.0)
                .gap(6.0)
                .center()
                .radius(10.0)
                .fill(c.layer_01)
                .border(1.0, c.border_muted)
                .child(icons::glyph(shaman_icons::FOLDER, 22.0, c.icon_faint))
                .child(
                    text("No workspace roots yet")
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                )
                .child(
                    text("None is fine — you can add roots anytime or open any folder directly.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        );
    } else {
        let mut list = col().w_full().gap(8.0).child(
            text(format!(
                "Configured roots ({})",
                window.onboarding.roots_draft.len()
            ))
            .font(kit.ty.small_medium)
            .color(c.text_muted),
        );
        for (index, path) in window.onboarding.roots_draft.iter().enumerate() {
            list = list.child(
                row()
                    .key(root_row_key(index))
                    .w_full()
                    .px(12.0)
                    .py(10.0)
                    .gap(10.0)
                    .center_y()
                    .radius(8.0)
                    .fill(c.layer_01)
                    .border(1.0, c.border_base)
                    .child(icons::glyph(shaman_icons::FOLDER, 16.0, c.icon_muted))
                    .child(
                        text(path.clone())
                            .font(kit.ty.mono)
                            .color(c.text_base)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        IconButton::new(kit.glyph.close)
                            .variant(IconButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .label(format!("Remove {path}"))
                            .disabled(saving)
                            .on_press(move |w: &mut Window| w.onboarding_remove_root(index))
                            .build(kit)
                            .key(root_remove_key(index)),
                    ),
            );
        }
        wrap = wrap.child(list);
    }

    wrap
}

fn roots_input_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if bare(ev.mods) && ev.key == RuneKey::Enter {
        if !tx.key_repeat() {
            window.onboarding_add_root_from_input();
        }
        return true;
    }
    false
}

impl Window {
    pub(crate) fn onboarding_add_root_from_input(&mut self) {
        if self.onboarding.roots_saving.is_some() {
            return;
        }
        let trimmed = self.onboarding.roots_input.text.trim().to_owned();
        if trimmed.is_empty() {
            self.onboarding.roots_input_error =
                Some("Enter a folder path or choose one with Browse…".to_owned());
            return;
        }
        if let Err(refused) = WORKSPACE_ROOTS_LIST.accept(vec![trimmed.clone()]) {
            self.onboarding.roots_input_error = Some(refused.reason);
            return;
        }
        if self.onboarding.roots_draft.iter().any(|r| r == &trimmed) {
            self.onboarding.roots_input_error = Some(format!("{trimmed} is already listed."));
            return;
        }
        self.onboarding.roots_draft.push(trimmed);
        self.onboarding.roots_follows = false;
        self.onboarding.roots_input = rune::TextEdit::new("");
        self.onboarding.roots_input_error = None;
        self.onboarding.roots_error = None;
    }

    pub(crate) fn onboarding_remove_root(&mut self, index: usize) {
        if self.onboarding.roots_saving.is_some() {
            return;
        }
        if index < self.onboarding.roots_draft.len() {
            self.onboarding.roots_draft.remove(index);
            self.onboarding.roots_follows = false;
            self.onboarding.roots_input_error = None;
            self.onboarding.roots_error = None;
        }
    }

    /// Opens the real Directory Browser dialog for adding a Workspace root on this machine's Server.
    pub(crate) fn onboarding_browse_root(&mut self) {
        if self.onboarding.roots_saving.is_some() {
            return;
        }
        self.open_directory_browser(DirectoryBrowserProvenance::FromOnboarding);
    }

    /// Receives a directory chosen in the Directory Browser while on Step 3.
    pub(crate) fn onboarding_choose_root_directory(&mut self, path: PathBuf) {
        let spelled = path.to_string_lossy().into_owned();
        if !self.onboarding.roots_draft.iter().any(|r| r == &spelled) {
            self.onboarding.roots_draft.push(spelled);
            self.onboarding.roots_follows = false;
        }
        self.onboarding.roots_input_error = None;
        self.onboarding.roots_error = None;
    }

    pub(crate) fn onboarding_confirm_roots(&mut self) {
        // If there is pending text in the input field, try adding it first so nothing typed is lost.
        if !self.onboarding.roots_input.text.trim().is_empty() {
            self.onboarding_add_root_from_input();
            if self.onboarding.roots_input_error.is_some() {
                return;
            }
        }
        if self.onboarding.roots_draft == self.model.settings().workspace.roots {
            self.onboarding.close();
            self.onboarding.dismissed_this_connection = true;
            self.mark_server_onboarded();
            return;
        }
        let request_id = self.settings.take_request_id();
        self.onboarding.roots_saving = Some(request_id);
        self.onboarding.roots_error = None;
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(SettingMutation::WorkspaceRoots {
                value: Some(self.onboarding.roots_draft.clone()),
            }),
        })]);
    }
}
