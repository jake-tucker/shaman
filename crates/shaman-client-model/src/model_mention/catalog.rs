//! Combine the model catalogs the client can read into one set of suggestions.
use super::PREFIX;
use crate::{
    client::ClientModel, completion::AUTOCOMPLETE_LIMIT, matching::fuzzy_score,
    model_picker::ModelKey,
};
use shaman_protocol::{
    ModelAvailability, ModelId, Outlook, ProviderCatalogStatus, ProviderId, RemoteStatus,
};
use std::collections::HashMap;

/// One row across the catalogs, independent of the session's fixed provider.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionCandidate {
    pub key: ModelKey,
    pub provider_glyph: Option<char>,
    pub label: String,
    pub machines: Vec<String>,
    pub warning: bool,
}

impl MentionCandidate {
    pub fn reference(&self) -> String {
        format!("{PREFIX}{}/{}", self.key.provider, self.key.model)
    }

    pub fn title(&self) -> String {
        if self.warning {
            format!("⚠ {}", self.label)
        } else {
            self.label.clone()
        }
    }

    pub fn machine_names(&self) -> String {
        self.machines.join(", ")
    }

    pub fn detail(&self) -> String {
        format!(
            "{}/{} · {}",
            self.key.provider,
            self.key.model,
            self.machine_names()
        )
    }
}

pub struct MentionMatches {
    pub offered: Vec<MentionCandidate>,
    pub selected: usize,
}

struct Match {
    score: Option<usize>,
    here: bool,
    candidate: MentionCandidate,
}

impl Match {
    fn order(&self) -> (Option<usize>, bool, &str, &str, &str) {
        let item = &self.candidate;
        (
            self.score,
            !self.here,
            &item.label,
            item.key.provider.as_str(),
            item.key.model.as_str(),
        )
    }
}

fn score(query: &str, name: &str, id: &str) -> Option<usize> {
    fuzzy_score(query, name)
        .into_iter()
        .chain(fuzzy_score(query, id))
        .min()
}

impl ClientModel {
    /// A display label only. The reference in the prompt remains the exact
    /// provider/model pair, independent of the catalogs available to this reader.
    pub fn model_mention_label(&self, reference: &str) -> Option<String> {
        let (provider, model) = reference.strip_prefix(PREFIX)?.split_once('/')?;
        let provider = ProviderId::new(provider);
        let model = ModelId::new(model);
        let picker = self.model_picker();
        let here = self.open_origin();
        let origin = std::iter::once(here.clone())
            .chain(
                std::iter::once(Outlook::Local)
                    .chain(self.mention_remotes())
                    .filter(|origin| origin != here),
            )
            .find(|origin| picker.cached_model_on(origin, &provider, &model).is_some())
            .unwrap_or_else(|| here.clone());
        let name = picker.display_name_on(&origin, &provider);
        let model = picker.model_display_name_on(&origin, &provider, &model);
        let icon = picker
            .glyph_on(&origin, &provider)
            .map(|glyph| format!("{glyph} "))
            .unwrap_or_default();
        Some(format!("{icon}{name} · {model}"))
    }

    /// Keep a readable machine's catalog stream open during recovery so
    /// its suggestions can return as soon as it answers.
    pub fn mention_remotes(&self) -> impl Iterator<Item = Outlook> + '_ {
        self.remotes()
            .listed()
            .iter()
            .filter(|remote| remote.status == RemoteStatus::Available)
            .map(|remote| Outlook::Remote(remote.name.clone()))
            .filter(|origin| self.access_on(origin).reads())
    }

    pub fn model_mentions(&self, query: &str, highlighted: Option<&ModelKey>) -> MentionMatches {
        let mut found = HashMap::new();
        // Group before filtering. Two machines can publish different names
        // for the same id. Searching either name should show both machines.
        for origin in std::iter::once(Outlook::Local).chain(self.mention_remotes()) {
            if self.connection().is_unreachable(&origin) {
                continue;
            }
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
                    let by_provider =
                        |q| score(q, &provider.display_name, provider.provider.as_str());
                    let by_model = |q| score(q, &model.display_name, model.id.as_str());
                    let rank = match query.split_once('/') {
                        Some((p, m)) => by_provider(p).zip(by_model(m)).map(|(p, m)| p + m),
                        None => by_model(query).into_iter().chain(by_provider(query)).min(),
                    };
                    let key = ModelKey::from_model(model);
                    let entry = found.entry(key.clone()).or_insert_with(|| Match {
                        score: None,
                        here: false,
                        candidate: MentionCandidate {
                            key,
                            provider_glyph: None,
                            label: String::new(),
                            machines: Vec::new(),
                            warning: false,
                        },
                    });
                    entry.score = entry.score.into_iter().chain(rank).min();
                    entry.here |= here;
                    let candidate = &mut entry.candidate;
                    if here || candidate.label.is_empty() {
                        candidate.provider_glyph =
                            shaman_icons::provider_glyph_for(&provider.provider, provider.kind);
                        candidate.label =
                            format!("{} · {}", provider.display_name, model.display_name);
                    }
                    candidate.warning |= model.details.has_warning();
                    let machine = origin.remote_name().unwrap_or("local");
                    if candidate.machines.last().is_none_or(|name| name != machine) {
                        candidate.machines.push(machine.to_owned());
                    }
                }
            }
        }
        let mut ranked: Vec<_> = found
            .into_values()
            .filter(|row| row.score.is_some())
            .collect();
        ranked.sort_by(|left, right| left.order().cmp(&right.order()));
        let mut selected = ranked
            .iter()
            .position(|row| Some(&row.candidate.key) == highlighted)
            .unwrap_or(0);
        if selected >= AUTOCOMPLETE_LIMIT {
            ranked.swap(selected, AUTOCOMPLETE_LIMIT - 1);
            selected = AUTOCOMPLETE_LIMIT - 1;
        }
        let offered = ranked
            .into_iter()
            .take(AUTOCOMPLETE_LIMIT)
            .map(|row| row.candidate)
            .collect();
        MentionMatches { offered, selected }
    }
}
