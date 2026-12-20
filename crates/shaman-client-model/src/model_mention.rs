//! Model references in plain prompt text. No catalog or live provider is
//! needed to read one back.
use pulldown_cmark::{Event, Parser, Tag};
use std::ops::Range;

fn boundary(before: &str) -> bool {
    before
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || "([{\"',".contains(c))
}

fn code_ranges(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    Parser::new(text)
        .into_offset_iter()
        .filter_map(|(event, span)| {
            matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))).then_some(span)
        })
}

/// Byte ranges for the references to highlight outside Markdown code.
pub fn spans(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut code = (text.contains("model:") && text.contains(['`', '~', '\n']))
        .then(|| code_ranges(text).peekable());
    text.match_indices("model:").filter_map(move |(start, _)| {
        if !boundary(&text[..start]) {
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
    let raw = text.strip_prefix("model:")?;
    let provider = raw
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
        .next()?;
    if provider.is_empty() {
        return None;
    }
    let model = raw[provider.len()..].strip_prefix('/')?;
    let mut brackets = 0usize;
    let end = model
        .find(|c: char| match c {
            '[' => {
                brackets += 1;
                false
            }
            ']' if brackets > 0 => {
                brackets -= 1;
                false
            }
            _ => c.is_whitespace() || c.is_control() || ",;`'\"(){}<>]".contains(c),
        })
        .unwrap_or(model.len());
    let id = model[..end].trim_end_matches(['.', ':', '!', '?']);
    (!id.is_empty()).then_some(text.len() - model.len() + id.len())
}

use crate::{
    client::ClientModel, completion::AUTOCOMPLETE_LIMIT, matching::fuzzy_score,
    model_picker::ModelKey,
};
use shaman_protocol::{ModelAvailability, Outlook, ProviderCatalogStatus, RemoteStatus};
use std::collections::HashMap;

/// One row across the catalogs, independent of the session's fixed provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionCandidate {
    pub key: ModelKey,
    pub label: String,
    pub machines: Vec<String>,
    pub warning: bool,
}

impl MentionCandidate {
    pub fn reference(&self) -> String {
        format!("model:{}/{}", self.key.provider, self.key.model)
    }

    pub fn detail(&self) -> String {
        format!(
            "{}/{} · {}",
            self.key.provider,
            self.key.model,
            self.machines.join(", ")
        )
    }
}

pub struct MentionMatches {
    pub offered: Vec<MentionCandidate>,
    pub selected: usize,
}

impl ClientModel {
    /// Machines whose catalogs may supply completions. Read access is
    /// enough to name a model, even when the broker cannot delegate there.
    pub fn mention_remotes(&self) -> impl Iterator<Item = Outlook> + '_ {
        self.remotes()
            .listed()
            .iter()
            .filter(|remote| remote.status == RemoteStatus::Available)
            .map(|remote| Outlook::Remote(remote.name.clone()))
            .filter(|origin| {
                self.access_on(origin).reads() && !self.connection().is_unreachable(origin)
            })
    }

    pub fn model_mentions(&self, query: &str, highlighted: Option<&ModelKey>) -> MentionMatches {
        let mut found = HashMap::new();
        // Group before filtering. Two machines can publish different names
        // for the same id. Searching either name should show both machines.
        for origin in std::iter::once(Outlook::Local).chain(self.mention_remotes()) {
            let here = &origin == self.open_origin();
            for provider in self.model_picker().catalog_for(&origin) {
                if !matches!(
                    provider.status,
                    ProviderCatalogStatus::Fresh
                        | ProviderCatalogStatus::Warning { .. }
                        | ProviderCatalogStatus::Stale { .. }
                        | ProviderCatalogStatus::Refreshing
                ) {
                    continue;
                }
                for model in &provider.models {
                    if model.availability != ModelAvailability::Available {
                        continue;
                    }
                    let score = |q: &str, name: &str, id: &str| {
                        fuzzy_score(q, name)
                            .into_iter()
                            .chain(fuzzy_score(q, id))
                            .min()
                    };
                    let by_provider =
                        |q| score(q, &provider.display_name, provider.provider.as_str());
                    let by_model = |q| score(q, &model.display_name, model.id.as_str());
                    let rank = match query.split_once('/') {
                        Some((p, m)) => by_provider(p).zip(by_model(m)).map(|(p, m)| p + m),
                        None => by_model(query).into_iter().chain(by_provider(query)).min(),
                    };
                    let key = ModelKey::from_model(model);
                    let (best, elsewhere, candidate) =
                        found.entry(key.clone()).or_insert_with(|| {
                            (
                                usize::MAX,
                                true,
                                MentionCandidate {
                                    key,
                                    label: String::new(),
                                    machines: Vec::new(),
                                    warning: false,
                                },
                            )
                        });
                    *best = (*best).min(rank.unwrap_or(usize::MAX));
                    if here || candidate.label.is_empty() {
                        candidate.label =
                            format!("{} · {}", provider.display_name, model.display_name);
                    }
                    *elsewhere &= !here;
                    candidate.warning |= model.details.has_warning();
                    candidate
                        .machines
                        .push(origin.remote_name().unwrap_or("local").to_owned());
                }
            }
        }
        let mut ranked: Vec<_> = found
            .into_values()
            .filter(|(score, ..)| *score != usize::MAX)
            .collect();
        ranked.sort_by(|(s, a, l), (t, b, r)| {
            (
                s,
                a,
                &l.label,
                l.key.provider.as_str(),
                l.key.model.as_str(),
            )
                .cmp(&(
                    t,
                    b,
                    &r.label,
                    r.key.provider.as_str(),
                    r.key.model.as_str(),
                ))
        });
        let mut selected = ranked
            .iter()
            .position(|(_, _, item)| Some(&item.key) == highlighted)
            .unwrap_or(0);
        if selected >= AUTOCOMPLETE_LIMIT {
            ranked.swap(selected, AUTOCOMPLETE_LIMIT - 1);
            selected = AUTOCOMPLETE_LIMIT - 1;
        }
        let offered = ranked
            .into_iter()
            .take(AUTOCOMPLETE_LIMIT)
            .map(|(_, _, candidate)| candidate)
            .collect();
        MentionMatches { offered, selected }
    }
}

/// The shorthand being completed at the caret. Ordinary ampersands
/// are never expanded, even on an exact match.
pub fn trigger(text: &str, cursor: usize) -> Option<(&str, Range<usize>)> {
    let before = text.get(..cursor)?;
    let start = before.rfind(['&', ' ', '\t', '\n'])?;
    let query = before[start..].strip_prefix('&')?;
    if !boundary(&before[..start])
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
        let text = "λ (&acp/org/opus";
        assert_eq!(
            trigger(text, text.len()),
            Some(("acp/org/opus", 4..text.len()))
        );
    }
}
