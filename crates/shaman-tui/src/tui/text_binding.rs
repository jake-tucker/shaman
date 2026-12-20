//! Typed things bound to spans of a Prompt's text, which the model holds
//! ([`shaman_client_model::text_binding`]), and the style the TUI draws them
//! in.

use ratatui::style::Style;

use crate::theme::Theme;

pub(super) use shaman_client_model::text_binding::{
    BindingKind, BoundAttachment, TextBinding, TextBindings, UnitEdge, attachment_name, collapses,
};

/// What the TUI draws a binding's kind in, which the model names.
pub(super) trait BindingStyle {
    /// The style bound text is drawn in over the plain text around it.
    fn style(&self, theme: &Theme) -> Style;
}

impl BindingStyle for BindingKind {
    fn style(&self, theme: &Theme) -> Style {
        match self {
            Self::Skill(_)
            | Self::Attachment(_)
            | Self::Paste(_)
            | Self::Reference(_)
            | Self::ModelMention => theme.accent.primary,
        }
    }
}

const ISSUE: char = '◉';
const PULL_REQUEST: char = '⇄';
const _: () = assert!(ISSUE.len_utf8() == PULL_REQUEST.len_utf8());

/// The marks are part of layout only. Draft, selection and protocol offsets
/// are byte offsets in the user's words, without the marks.
pub(super) fn reference_icon(target: &crate::protocol::ComposerReference) -> char {
    if target.pull_request_ref().is_some() {
        PULL_REQUEST
    } else {
        ISSUE
    }
}

pub(super) fn reference_description(target: &crate::protocol::ComposerReference) -> String {
    let mut description = format!("{} {}", reference_icon(target), target.display_key);
    for words in [target.state.as_deref(), target.title.as_deref()]
        .into_iter()
        .flatten()
    {
        description.push_str(" · ");
        description.push_str(&crate::shown_text::shown(words, 256));
    }
    description
}

#[derive(Default)]
pub(super) struct MarkedText<'a> {
    pub(super) text: std::borrow::Cow<'a, str>,
    /// Each reference's start, in written and displayed bytes respectively.
    starts: Vec<(usize, usize)>,
}

impl<'a> MarkedText<'a> {
    pub(super) fn new(text: &'a str, bindings: &TextBindings) -> Self {
        let mut starts = Vec::new();
        let mut marked = String::new();
        let mut previous = 0;
        for binding in bindings.recognized_in(text) {
            if let BindingKind::Reference(target) = &binding.kind {
                let start = binding.span.start;
                marked.push_str(&text[previous..start]);
                starts.push((start, marked.len()));
                marked.push(reference_icon(target));
                previous = start;
            }
        }
        let text = if starts.is_empty() {
            text.into()
        } else {
            marked.push_str(&text[previous..]);
            marked.into()
        };
        Self { text, starts }
    }

    pub(super) fn displayed(&self, written: usize) -> usize {
        written + self.starts.partition_point(|&(at, _)| at < written) * ISSUE.len_utf8()
    }

    pub(super) fn span(&self, written: &std::ops::Range<usize>) -> std::ops::Range<usize> {
        self.displayed(written.start)..self.displayed(written.end)
    }

    pub(super) fn written(&self, displayed: usize) -> usize {
        displayed - self.starts.partition_point(|&(_, at)| at < displayed) * ISSUE.len_utf8()
    }
}
