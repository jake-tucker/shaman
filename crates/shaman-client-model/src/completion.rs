//! Completion filtering: what a draft offers to complete where the caret
//! stands, and the candidates it offers, ranked. A slash command's name is
//! completed from the catalog, and a Skill's from the Skill catalog the
//! Server reports, each by [`fuzzy_score`]. Which candidate is selected, and
//! how the list is shown and dismissed, is each Client's.

use std::{collections::HashSet, ops::Range};

use shaman_protocol::{ClientKind, SkillCatalog, SkillCatalogStatus, SkillDescriptor, SkillId};

use crate::{
    commands::{SemanticCommandId, catalog::SEMANTIC_COMMANDS},
    matching::fuzzy_score,
    text_binding::skill_invocation_can_start,
};

/// The most candidates a completion offers at once.
pub const AUTOCOMPLETE_LIMIT: usize = 10;

/// The slash command name a draft is completing, and the span a chosen
/// command replaces: a draft that is `/` and a word of no whitespace, all on
/// one line, with the caret at its end.
pub fn slash_trigger(text: &str, cursor: usize) -> Option<(&str, Range<usize>)> {
    if cursor != text.len() || text.contains('\n') {
        return None;
    }
    let query = text.strip_prefix('/')?;
    (!query.chars().any(char::is_whitespace)).then_some((query, 0..text.len()))
}

/// The commands a slash command's completion offers for `query` in the TUI,
/// best first and at most [`AUTOCOMPLETE_LIMIT`] of them: each command the TUI
/// offers with a slash command, ranked by its name, then its aliases, its title
/// and its description, a name before an alias before the words.
pub fn command_matches(query: &str) -> Vec<SemanticCommandId> {
    command_matches_for(ClientKind::Tui, query)
}

/// The commands a slash command's completion offers for `query` in `client`,
/// best first and at most [`AUTOCOMPLETE_LIMIT`] of them: leaves out commands
/// belonging solely to the other Client (such as the TUI's own commands in the
/// desktop app) and commands gated to another platform.
pub fn command_matches_for(client: ClientKind, query: &str) -> Vec<SemanticCommandId> {
    command_matches_for_on(client, crate::chord::Platform::current(), query)
}

/// [`command_matches_for`] evaluated against an explicit `platform`, hiding
/// commands gated to another platform (such as `/wsl` on macOS and Linux).
pub fn command_matches_for_on(
    client: ClientKind,
    platform: crate::chord::Platform,
    query: &str,
) -> Vec<SemanticCommandId> {
    let mut matches = SEMANTIC_COMMANDS
        .iter()
        .filter(|command| command.offered_to_on(client, platform))
        .filter_map(|command| {
            let slash = command.slash?;
            let score = fuzzy_score(query, slash.name)
                .into_iter()
                .chain(
                    slash
                        .aliases
                        .iter()
                        .filter_map(|alias| fuzzy_score(query, alias).map(|score| score + 10)),
                )
                .chain(fuzzy_score(query, command.title_for(client)).map(|score| score + 20))
                .chain(fuzzy_score(query, command.description).map(|score| score + 20))
                .min()?;
            Some((score, slash.name, command.id.as_str(), command.id))
        })
        .collect::<Vec<_>>();
    matches.sort_unstable_by_key(|(score, slash, id, _)| (*score, *slash, *id));
    // Keep the established short-terminal browse window stable when an empty
    // slash gives every command the same score. Pairing follows the existing
    // Model Options action there, choosing a Remote before forming a Pairing
    // with one; any typed part of `connect` or `pair` ranks normally.
    // Onboarding is taken once, and again only on purpose, so it waits past
    // that window rather than pushing Pairing out of it, and so does the
    // Usage Metrics view, looked in on now and then rather than worked in,
    // and `/move`, asked of a Session now and then with a path in hand.
    // Each command moves to just after the one it follows, in this order, so
    // `/options` is followed by `/connect`, `/pair`, `/onboarding`,
    // `/metrics`, `/move` and what is done with issues and pull requests, the
    // first two inside the window.
    if query.is_empty() {
        for (id, follows) in [
            (
                SemanticCommandId::ConnectOpen,
                SemanticCommandId::ModelOptions,
            ),
            (SemanticCommandId::PairOpen, SemanticCommandId::ConnectOpen),
            (
                SemanticCommandId::OnboardingOpen,
                SemanticCommandId::PairOpen,
            ),
            (
                SemanticCommandId::MetricsShow,
                SemanticCommandId::OnboardingOpen,
            ),
            (
                SemanticCommandId::SessionMove,
                SemanticCommandId::MetricsShow,
            ),
            (
                SemanticCommandId::IssuesToggle,
                SemanticCommandId::SessionMove,
            ),
            (
                SemanticCommandId::LinksToggle,
                SemanticCommandId::IssuesToggle,
            ),
            (SemanticCommandId::Watch, SemanticCommandId::LinksToggle),
            (
                SemanticCommandId::PullRequestUnwatch,
                SemanticCommandId::Watch,
            ),
            (
                SemanticCommandId::WatchesOpen,
                SemanticCommandId::PullRequestUnwatch,
            ),
            (SemanticCommandId::GitCommit, SemanticCommandId::WatchesOpen),
            (SemanticCommandId::GitPush, SemanticCommandId::GitCommit),
            (
                SemanticCommandId::GitPullRequest,
                SemanticCommandId::GitPush,
            ),
            (
                SemanticCommandId::GitCommitPush,
                SemanticCommandId::GitPullRequest,
            ),
            (
                SemanticCommandId::GitCommitPushPullRequest,
                SemanticCommandId::GitCommitPush,
            ),
            (
                SemanticCommandId::PullRequestCheckout,
                SemanticCommandId::GitCommitPushPullRequest,
            ),
            (
                SemanticCommandId::VisualSaveHtml,
                SemanticCommandId::PullRequestCheckout,
            ),
        ] {
            let Some(position) = matches.iter().position(|(_, _, _, held)| *held == id) else {
                continue;
            };
            let command = matches.remove(position);
            let after = matches
                .iter()
                .position(|(_, _, _, held)| *held == follows)
                .map_or(matches.len(), |followed| followed + 1);
            matches.insert(after, command);
        }
    }
    matches
        .into_iter()
        .take(AUTOCOMPLETE_LIMIT)
        .map(|(_, _, _, id)| id)
        .collect()
}

/// The current shorthand, including any repository qualifier. It remains
/// ordinary text until a suggestion is chosen.
pub fn reference_trigger(text: &str, cursor: usize) -> Option<(&str, Range<usize>)> {
    let prefix = text.get(..cursor)?;
    let hash = prefix.rfind('#')?;
    let start = prefix[..hash]
        .rfind(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '{'))
        .map_or(0, |i| i + prefix[i..].chars().next().unwrap().len_utf8());
    let token = &prefix[start..];
    let (repo, query) = token.split_once('#')?;
    if !repo.is_empty()
        && (repo.matches('/').count() > 1
            || repo.split('/').any(|part| {
                matches!(part, "" | "." | "..")
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }))
    {
        return None;
    }
    // A bare # followed by a space is a heading, and words after a
    // number belong to the message. Only a title can span several words.
    if query
        .split_once(' ')
        .is_some_and(|(first, _)| first.is_empty() || first.bytes().all(|b| b.is_ascii_digit()))
        || !query
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' '))
    {
        return None;
    }
    Some((token, start..cursor))
}

/// The Skill name a draft is completing where the caret stands, and the span
/// a chosen Skill replaces: a `$` that can begin a Skill Invocation, within
/// the token the caret ends, and what follows it up to the caret.
pub fn skill_trigger(text: &str, cursor: usize) -> Option<(&str, Range<usize>)> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let token_start = text[..cursor]
        .char_indices()
        .rev()
        .find_map(|(index, character)| {
            character
                .is_whitespace()
                .then_some(index + character.len_utf8())
        })
        .unwrap_or(0);
    let start =
        text[token_start..cursor]
            .char_indices()
            .rev()
            .find_map(|(offset, character)| {
                let start = token_start + offset;
                (character == '$' && skill_invocation_can_start(text, start)).then_some(start)
            })?;
    let query = &text[start + 1..cursor];
    Some((query, start..cursor))
}

/// What a Skill completion offers for a query, as the Skill catalog stands.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SkillCompletion {
    /// The Skills that may be chosen, best first.
    pub offered: Vec<SkillDescriptor>,
    /// Skills the query matches in a catalog that is refreshing or stale,
    /// shown as they were last read and not to be chosen.
    pub stale: Vec<SkillDescriptor>,
    /// Skills the query matches that the draft may not take, since it
    /// already invokes as many distinct Skills as its Provider allows.
    pub disabled: Vec<SkillDescriptor>,
    /// What the catalog has to say beside them: that it is loading or
    /// refreshing, or why it could not be read.
    pub message: Option<String>,
}

/// What a Skill completion offers for `query` from `catalog`, where the
/// draft already invokes `bound_skills`: no catalog yet is one loading.
pub fn skill_completion(
    query: &str,
    catalog: Option<&SkillCatalog>,
    bound_skills: &HashSet<SkillId>,
) -> SkillCompletion {
    let (mut offered, stale, message) = match catalog.map(|catalog| &catalog.status) {
        None | Some(SkillCatalogStatus::Loading) => {
            (Vec::new(), Vec::new(), Some("Loading skills…".to_owned()))
        }
        Some(SkillCatalogStatus::Fresh { warning }) => (
            catalog.map_or_else(Vec::new, |catalog| skill_matches(query, catalog)),
            Vec::new(),
            warning.clone(),
        ),
        Some(SkillCatalogStatus::Refreshing) => (
            Vec::new(),
            catalog.map_or_else(Vec::new, |catalog| skill_matches(query, catalog)),
            Some("Refreshing skills…".to_owned()),
        ),
        Some(SkillCatalogStatus::Stale { message }) => (
            Vec::new(),
            catalog.map_or_else(Vec::new, |catalog| skill_matches(query, catalog)),
            Some(format!("Skills unavailable · {message}")),
        ),
        Some(SkillCatalogStatus::Unavailable { message }) => (
            Vec::new(),
            Vec::new(),
            Some(format!("Skills unavailable · {message}")),
        ),
        Some(SkillCatalogStatus::Unknown) => (
            Vec::new(),
            Vec::new(),
            Some("Skills stand in a way this Shaman does not know".to_owned()),
        ),
    };
    let mut disabled = Vec::new();
    if let Some(limit) = catalog.and_then(|catalog| {
        matches!(catalog.status, SkillCatalogStatus::Fresh { .. })
            .then_some(catalog.capabilities.max_distinct_invocations)
            .flatten()
    }) && bound_skills.len() >= limit as usize
    {
        let (still_available, at_limit): (Vec<_>, Vec<_>) = offered
            .into_iter()
            .partition(|skill| bound_skills.contains(&skill.id));
        offered = still_available;
        disabled = at_limit;
    }
    SkillCompletion {
        offered,
        stale,
        disabled,
        message,
    }
}

/// The Skills of `catalog` matching `query`, best first and at most
/// [`AUTOCOMPLETE_LIMIT`] of them, by name before description.
fn skill_matches(query: &str, catalog: &SkillCatalog) -> Vec<SkillDescriptor> {
    let mut matches = catalog
        .skills
        .iter()
        .filter_map(|skill| {
            let score = fuzzy_score(query, &skill.name)
                .into_iter()
                .chain(fuzzy_score(query, &skill.description).map(|score| score + 1_000))
                .min()?;
            Some((
                score,
                skill.name.to_ascii_lowercase(),
                skill.id.as_str(),
                skill,
            ))
        })
        .collect::<Vec<_>>();
    matches.sort_unstable_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
            .then_with(|| left.2.cmp(right.2))
    });
    matches
        .into_iter()
        .take(AUTOCOMPLETE_LIMIT)
        .map(|(_, _, _, skill)| skill.clone())
        .collect()
}

#[cfg(test)]
mod tests;
