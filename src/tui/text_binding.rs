//! Typed things bound to spans of a Prompt's text, which the model holds
//! ([`shaman_client_model::text_binding`]), and the style the TUI draws them
//! in.

use ratatui::style::Style;

use crate::theme::Theme;

pub(super) use shaman_client_model::text_binding::{
    BindingKind, BoundAttachment, SkillIssue, TextBinding, TextBindings, UnitEdge, attachment_name,
    collapses, image_label, paste_label,
};

/// What the TUI draws a binding's kind in, which the model names.
pub(super) trait BindingStyle {
    /// The style bound text is drawn in over the plain text around it.
    fn style(&self, theme: &Theme) -> Style;
}

impl BindingStyle for BindingKind {
    fn style(&self, theme: &Theme) -> Style {
        match self {
            Self::Skill(_) | Self::Attachment(_) | Self::Paste(_) => theme.accent.primary,
        }
    }
}
