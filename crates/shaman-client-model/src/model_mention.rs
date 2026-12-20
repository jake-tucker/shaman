//! Model references in plain prompt text. No catalog or live provider is
//! needed to read one back.
use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag};
use std::ops::Range;

mod catalog;
pub use catalog::{MentionCandidate, MentionMatches};

pub const PREFIX: &str = "model:";

fn trigger_boundary(before: &str) -> bool {
    before
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || "([{".contains(c))
}

fn code_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    Parser::new(text)
        .into_offset_iter()
        .filter_map(|(event, span)| {
            matches!(
                event,
                Event::Code(_) | Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_)))
            )
            .then_some(span)
        })
}

/// Byte ranges for the references to highlight outside Markdown code.
pub fn spans(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut code = (text.contains(PREFIX) && text.contains(['`', '~', '\n']))
        .then(|| code_ranges(text).peekable());
    text.match_indices(PREFIX).filter_map(move |(start, _)| {
        if !trigger_boundary(&text[..start]) && !text[..start].ends_with(['"', '\'', ',']) {
            return None;
        }
        if let Some(code) = &mut code {
            while code.next_if(|range| range.end <= start).is_some() {}
            if code.peek().is_some_and(|range| range.contains(&start)) {
                return None;
            }
        }
        Some(start..start + reference_len(&text[start..])?)
    })
}

/// Only the first slash separates IDs. Keep nested model paths, colons
/// and bracketed context sizes like opus[1m] intact.
pub(crate) fn reference_len(text: &str) -> Option<usize> {
    let raw = text.strip_prefix(PREFIX)?;
    let provider = raw
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
        .next()?;
    if provider.is_empty() {
        return None;
    }
    let model = raw[provider.len()..].strip_prefix('/')?;
    let mut end = model
        .find(|c: char| c.is_whitespace() || c.is_control() || ",;`'\"(){}<>[]".contains(c))
        .unwrap_or(model.len());
    if end > 0
        && let Some(rest) = model[end..].strip_prefix('[')
        && let Some((suffix, _)) = rest.split_once(']')
        && !suffix.is_empty()
        && suffix.chars().all(|c| c.is_ascii_alphanumeric())
    {
        end += suffix.len() + 2;
    }
    let id = model[..end].trim_end_matches(['.', ':', '!', '?']);
    (!id.is_empty()).then_some(text.len() - model.len() + id.len())
}

/// The shorthand being completed at the caret. Ordinary ampersands
/// are never expanded, even on an exact match.
pub fn trigger(text: &str, cursor: usize) -> Option<(&str, Range<usize>)> {
    let before = text.get(..cursor)?;
    let start = before.rfind(['&', ' ', '\t', '\n'])?;
    let query = before[start..].strip_prefix('&')?;
    if !trigger_boundary(&before[..start])
        || before[..start]
            .rsplit(char::is_whitespace)
            .next()?
            .contains("://")
        || text[start..].starts_with("&&")
        || query.contains(|c: char| c.is_whitespace() || "`(),;{}<>".contains(c))
    {
        return None;
    }
    if text.contains(['`', '~', '\n']) && code_ranges(text).any(|r| r.contains(&start)) {
        return None;
    }
    Some((query, start..cursor))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_mention_trigger_is_word_initial_and_ignores_code_and_operators() {
        for text in [
            "&&",
            "a&b",
            "x?a=b&foo",
            "https://example.com/a,&b",
            "https://example.com/a(&b",
            "a,&opus",
            "'&opus",
            "(&&",
            "`&opus`",
            "~~~\n&opus",
            "ask &opus ",
        ] {
            assert!(
                trigger(text, text.trim_end_matches('`').len()).is_none(),
                "{text}"
            );
        }
        assert_eq!(trigger("&", 1), Some(("", 0..1)));
        assert!(trigger("    &opus\n", 9).is_some());
        assert_eq!(spans("    model:a/b\n").next(), Some(4..13));
        let text = "λ (&acp/org/opus";
        assert_eq!(
            trigger(text, text.len()),
            Some(("acp/org/opus", 4..text.len()))
        );
    }

    #[test]
    fn model_mentions_stop_before_adjacent_labels_and_never_overlap() {
        let text = "model:a/x[model:b/c] model:a/x[1m][Paste 1: 3 lines]";
        let names = spans(text).map(|range| &text[range]).collect::<Vec<_>>();
        assert_eq!(names, ["model:a/x", "model:b/c", "model:a/x[1m]"]);
    }
}
