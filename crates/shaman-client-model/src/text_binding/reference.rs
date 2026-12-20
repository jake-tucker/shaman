//! A selected suggestion or a URL pasted outside Markdown code. This is the
//! only place pasted words are scanned. Typed words never acquire a target.
use pulldown_cmark::{Event, Parser, Tag};
use shaman_protocol::{ComposerReference, ReferenceBinding};

use super::{BindingKind, TextBinding, TextBindings};

/// The serving server's answer for this workspace, held alongside a folded
/// paste so that a move or subsequent search cannot change what it contains.
#[derive(Clone, Debug, Default, Eq, PartialEq, Hash)]
pub struct ReferenceScope {
    pub(crate) primary: Option<shaman_protocol::IssueScopeRef>,
    pub(crate) hosts: Option<Vec<String>>,
}

impl ReferenceScope {
    pub fn label(&self, target: &ComposerReference) -> String {
        let (host, repository) = target.location();
        if self.primary.as_ref().is_some_and(|primary| {
            host.eq_ignore_ascii_case(&primary.host)
                && repository.eq_ignore_ascii_case(&primary.scope)
        }) {
            target.display_key.clone()
        } else {
            target.label()
        }
    }

    fn recognise(&self, url: &str) -> Option<ComposerReference> {
        let target = ComposerReference::of_page(url)?;
        let (host, _) = target.location();
        let recognised = match &self.hosts {
            Some(hosts) => hosts
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(host)),
            None => host == "github.com" || host.ends_with(".ghe.com"),
        };
        recognised.then_some(target)
    }
}

pub fn pasted_references(text: &str) -> Vec<ReferenceBinding> {
    ReferenceScope::default().references(text)
}

impl ReferenceScope {
    pub(crate) fn references(&self, text: &str) -> Vec<ReferenceBinding> {
        if !text.contains("://") {
            return Vec::new();
        }
        let mut code = Parser::new(text)
            .into_offset_iter()
            .filter_map(|(event, span)| {
                matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))).then_some(span)
            })
            .peekable();
        let mut result = Vec::new();
        let mut through = 0;
        for (colon, _) in text.match_indices("://") {
            let Some(start) = colon.checked_sub(5) else {
                continue;
            };
            if start < through
                || !text.is_char_boundary(start)
                || text[..start]
                    .ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '/' | '='))
            {
                continue;
            }
            while code.next_if(|span| span.end <= start).is_some() {}
            if code.peek().is_some_and(|span| span.contains(&start)) {
                continue;
            }
            let url = text[start..]
                .split(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '<' | '>' | '"' | '\'' | '`' | '[' | ']' | '(' | ')' | '{' | '}' | '|'
                        )
                })
                .next()
                .unwrap_or_default()
                .trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '~']);
            through = start + url.len();
            if let Some(target) = self.recognise(url) {
                result.push(ReferenceBinding {
                    span: (start..through).into(),
                    target,
                });
            }
        }
        result
    }
}

/// Replace only the URL bytes, retaining the prose and the destination of
/// each occurrence even when multiple markers are displayed identically.
pub fn reference_paste(text: &str, scope: &ReferenceScope) -> (String, Vec<ReferenceBinding>) {
    let mut references = scope.references(text);
    let mut written = String::with_capacity(text.len());
    let mut copied = 0;
    for binding in &mut references {
        let range = binding.span.range();
        written.push_str(&text[copied..range.start]);
        let start = written.len();
        written.push_str(&scope.label(&binding.target));
        binding.span = (start..written.len()).into();
        copied = range.end;
    }
    written.push_str(&text[copied..]);
    (written, references)
}

impl TextBindings {
    pub(super) fn references(&self) -> Vec<ReferenceBinding> {
        self.0
            .iter()
            .filter_map(|binding| match &binding.kind {
                BindingKind::Reference(target) => Some(ReferenceBinding {
                    span: binding.span.clone().into(),
                    target: target.clone(),
                }),
                _ => None,
            })
            .collect()
    }
    pub(crate) fn bind_reference(&mut self, reference: &ReferenceBinding) -> bool {
        let span = reference.span.range();
        if let Some(binding) = self.0.iter_mut().find(|binding| binding.span == span) {
            let BindingKind::Reference(target) = &mut binding.kind else {
                return false;
            };
            if *target == reference.target {
                return false;
            }
            target.clone_from(&reference.target);
        } else {
            if self.overlaps(&span) {
                return false;
            }
            self.bind(span, BindingKind::Reference(reference.target.clone()));
        }
        true
    }
    pub(crate) fn retain_references(
        &mut self,
        mut keep: impl FnMut(&std::ops::Range<usize>) -> bool,
    ) -> bool {
        let before = self.0.len();
        self.0
            .retain(|b| !matches!(b.kind, BindingKind::Reference(_)) || keep(&b.span));
        self.0.len() != before
    }

    pub(crate) fn insert_references(&mut self, start: usize, references: Vec<ReferenceBinding>) {
        if references.is_empty() {
            return;
        }
        self.0.extend(references.into_iter().map(|r| TextBinding {
            span: start + r.span.start as usize..start + r.span.end as usize,
            kind: BindingKind::Reference(r.target),
        }));
        self.0.sort_by_key(|b| b.span.start);
    }
}
