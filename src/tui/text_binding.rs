//! Typed things bound to spans of a Prompt's text, which the model holds
//! ([`shaman_client_model::text_binding`]), and the style the TUI draws them
//! in.

use ratatui::style::Style;

use crate::theme::Theme;

pub(super) use shaman_client_model::text_binding::{
    BindingKind, BoundAttachment, SkillIssue, TextBinding, TextBindings, UnitEdge, attachment_name,
    collapses, image_label, paste_label,
};

/// The style text bound as `kind` is drawn in over the plain text around it.
pub(super) fn binding_style(kind: &BindingKind, theme: &Theme) -> Style {
    match kind {
        BindingKind::Skill(_) | BindingKind::Attachment(_) | BindingKind::Paste(_) => {
            theme.accent.primary
        }
    }
}
