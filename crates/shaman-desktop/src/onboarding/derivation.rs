//! Step 2 of desktop onboarding: **Derivation**.
//!
//! Lets the reader choose which model derives session titles, icons, and branch names:
//! `Provider's default`, `Off`, or any model from currently enabled & usable providers (with real
//! `ModelOptionDescriptor` select/toggle controls). Pins `SettingMutation::DerivationErrand` on
//! Continue and holds until the Server confirms it landed.

use rune::{Cursor, El, col, el, icon, row, text};
use rune_kit::Kit;
use shaman_client_model::model_picker::ProviderModels;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{
    AgentSelection, DerivationErrand, ModelDescriptor, ModelOptionId, ModelOptionKind,
    ModelOptionSelection, ModelOptionValue, Outlook, ProviderCatalogStatus, ProviderId,
    ProviderSource, SettingMutation,
};

use crate::icons;
use crate::run::Ask;
use crate::window::Window;

pub(crate) const DEFAULT_KEY: &str = "onboarding-derivation-default";
pub(crate) const OFF_KEY: &str = "onboarding-derivation-off";
pub(crate) const FEATURED_KEY: &str = "onboarding-derivation-featured";
pub(crate) const ERROR_KEY: &str = "onboarding-derivation-error";

pub(crate) fn model_chip_key(provider: &ProviderId, model_id: &str) -> String {
    format!("onboarding-derivation-model-{provider}-{model_id}")
}

pub(crate) fn option_choice_key(option_id: &str, choice_id: &str) -> String {
    format!("onboarding-derivation-option-{option_id}-{choice_id}")
}

pub(crate) fn option_toggle_key(option_id: &str) -> String {
    format!("onboarding-derivation-option-{option_id}")
}

/// Short summary shown under "Derivation" in the left rail.
pub(crate) fn summary(window: &Window) -> String {
    match &window.onboarding.derivation {
        DerivationErrand::FollowSession => "Provider's default".to_owned(),
        DerivationErrand::Off => "Off".to_owned(),
        DerivationErrand::Pinned(selection) => {
            let name = find_model(window, &selection.provider, selection.model.as_str())
                .map(|(_, model)| model.display_name.clone())
                .unwrap_or_else(|| selection.model.as_str().to_owned());
            if selection.options.is_empty() {
                name
            } else {
                let opts = selection
                    .options
                    .iter()
                    .filter_map(|opt| match &opt.value {
                        ModelOptionValue::Select { choice } => Some(choice.as_str().to_owned()),
                        ModelOptionValue::Toggle { enabled } => Some(if *enabled {
                            format!("{}: on", opt.id.as_str())
                        } else {
                            format!("{}: off", opt.id.as_str())
                        }),
                        ModelOptionValue::Unknown => None,
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                if opts.is_empty() {
                    name
                } else {
                    format!("{name} ({opts})")
                }
            }
        }
    }
}

/// Providers whose models may derive: enabled in Settings and not unavailable in the Local catalog.
pub(crate) fn usable_providers(window: &Window) -> Vec<&ProviderModels> {
    let settings = window.model.settings();
    window
        .model
        .model_picker()
        .catalog_for(&Outlook::Local)
        .iter()
        .filter(|provider| {
            settings.provider_enabled(
                &provider.provider,
                ProviderSource::of_catalogued(&provider.provider),
            ) && !matches!(
                provider.status,
                ProviderCatalogStatus::Disabled | ProviderCatalogStatus::Unavailable { .. }
            )
        })
        .collect()
}

fn find_model<'a>(
    window: &'a Window,
    provider_id: &ProviderId,
    model_id: &str,
) -> Option<(&'a ProviderModels, &'a ModelDescriptor)> {
    usable_providers(window).into_iter().find_map(|provider| {
        if &provider.provider != provider_id {
            return None;
        }
        provider
            .models
            .iter()
            .find(|model| model.id.as_str() == model_id)
            .map(|model| (provider, model))
    })
}

fn provider_display_name(window: &Window, provider: &ProviderId) -> String {
    shaman_client_model::provider_management::listed_with_natives(
        window.settings.providers.inventory.as_ref(),
    )
    .into_iter()
    .find(|(entry, _)| &entry.id == provider)
    .map(|(entry, _)| entry.display_name.clone())
    .unwrap_or_else(|| provider.as_str().to_owned())
}

/// Picks a low-cost featured model from the user's usable providers, preferring
/// models marked [`shaman_protocol::ModelPriceCategory::Low`] and otherwise
/// falling back to the first catalogued model.
fn featured_model<'a>(
    providers: &[&'a ProviderModels],
) -> Option<(&'a ProviderModels, &'a ModelDescriptor)> {
    providers
        .iter()
        .find_map(|provider| {
            provider
                .models
                .iter()
                .find(|model| {
                    model.details.price_category == Some(shaman_protocol::ModelPriceCategory::Low)
                })
                .map(|model| (*provider, model))
        })
        .or_else(|| {
            providers
                .iter()
                .find_map(|provider| provider.models.first().map(|model| (*provider, model)))
        })
}

/// Renders Step 2 (Derivation) in the right canvas.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let current = &window.onboarding.derivation;
    let providers = usable_providers(window);
    let featured = featured_model(&providers);

    let cols = if featured.is_some() { 3 } else { 2 };
    let mut top_cards = row().w_full().gap(12.0).equal_columns(cols);

    top_cards = top_cards.child(featured_card(
        DEFAULT_KEY,
        "Provider's default",
        "Automatic",
        "Follows each session's provider with its lightweight default.",
        *current == DerivationErrand::FollowSession,
        kit,
        |w: &mut Window| w.onboarding_select_derivation(DerivationErrand::FollowSession),
    ));

    if let Some((prov, model)) = featured {
        let active = matches!(
            current,
            DerivationErrand::Pinned(sel)
                if sel.provider == prov.provider && sel.model == model.id
        );
        let selection = model.default_agent_selection();
        let prov_name = provider_display_name(window, &prov.provider);
        top_cards = top_cards.child(featured_card(
            FEATURED_KEY,
            &model.display_name,
            "Quick pick",
            &format!("{prov_name} · fast for short derivations."),
            active,
            kit,
            move |w: &mut Window| {
                w.onboarding_select_derivation(DerivationErrand::Pinned(selection.clone()));
            },
        ));
    }

    top_cards = top_cards.child(featured_card(
        OFF_KEY,
        "Off",
        "Manual only",
        "Don't derive titles, icons, or branch names automatically.",
        *current == DerivationErrand::Off,
        kit,
        |w: &mut Window| w.onboarding_select_derivation(DerivationErrand::Off),
    ));

    let mut wrap = col().w_full().gap(18.0).child(
        col()
            .w_full()
            .gap(8.0)
            .child(
                text("Quick choices")
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            )
            .child(top_cards),
    );

    if !providers.is_empty() {
        let mut all_models = col().w_full().gap(10.0).child(
            text("Or pin any model from your enabled providers")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        );
        for provider in &providers {
            if provider.models.is_empty() {
                continue;
            }
            let mut chips = col().w_full().gap(6.0);
            for chunk in provider.models.chunks(3) {
                let mut chip_row = row().w_full().gap(8.0);
                for model in chunk {
                    let selected = matches!(
                        current,
                        DerivationErrand::Pinned(sel)
                            if sel.provider == provider.provider && sel.model == model.id
                    );
                    let selection = model.default_agent_selection();
                    chip_row = chip_row.child(
                        row()
                            .key(model_chip_key(&provider.provider, model.id.as_str()))
                            .role("button")
                            .label(model.display_name.clone())
                            .cursor(Cursor::Pointer)
                            .px(12.0)
                            .py(8.0)
                            .gap(6.0)
                            .center_y()
                            .radius(8.0)
                            .fill(if selected { c.bg_contrast } else { c.layer_01 })
                            .border(
                                1.0,
                                if selected {
                                    c.bg_contrast
                                } else {
                                    c.border_base
                                },
                            )
                            .hover_fill(if selected { c.contrast_hover } else { c.hover })
                            .on_press(move |w: &mut Window| {
                                w.onboarding_select_derivation(DerivationErrand::Pinned(
                                    selection.clone(),
                                ));
                            })
                            .child(
                                text(model.display_name.clone())
                                    .font(kit.ty.small_medium)
                                    .color(if selected {
                                        c.text_contrast
                                    } else {
                                        c.text_base
                                    }),
                            ),
                    );
                }
                chips = chips.child(chip_row);
            }
            all_models = all_models.child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(
                        row()
                            .gap(6.0)
                            .center_y()
                            .child(icons::glyph(
                                super::provider_glyph(&provider.provider, provider.kind),
                                13.0,
                                c.icon_muted,
                            ))
                            .child(
                                text(provider_display_name(window, &provider.provider))
                                    .font(kit.ty.small)
                                    .color(c.text_muted),
                            ),
                    )
                    .child(chips),
            );
        }
        wrap = wrap.child(all_models);
    }

    // Real model options for the pinned model (if any).
    if let DerivationErrand::Pinned(selection) = current
        && let Some((_, model)) = find_model(window, &selection.provider, selection.model.as_str())
    {
        let agent_options: Vec<_> = model.options_for_an_agent().collect();
        if !agent_options.is_empty() {
            let mut opts_panel = col()
                .w_full()
                .padding(14.0)
                .gap(12.0)
                .radius(10.0)
                .fill(c.layer_01)
                .border(1.0, c.border_base)
                .child(
                    text(format!("Options for {}", model.display_name))
                        .font(kit.ty.ui_medium)
                        .color(c.text_base),
                );
            for option in agent_options {
                let current_val = selection
                    .options
                    .iter()
                    .find(|v| v.id == option.id)
                    .map(|v| &v.value);
                let opt_id = option.id.clone();
                match &option.kind {
                    ModelOptionKind::Select { choices, default } => {
                        let effective = match current_val {
                            Some(ModelOptionValue::Select { choice }) => choice.as_str(),
                            _ => default.as_str(),
                        };
                        let mut choices_row = row().gap(6.0).center_y();
                        for choice in choices {
                            let active = effective == choice.id.as_str();
                            let id_for_click = opt_id.clone();
                            let choice_id = choice.id.clone();
                            choices_row = choices_row.child(
                                el().key(option_choice_key(opt_id.as_str(), choice.id.as_str()))
                                    .role("button")
                                    .label(choice.label.clone())
                                    .cursor(Cursor::Pointer)
                                    .px(10.0)
                                    .py(5.0)
                                    .radius(6.0)
                                    .fill(if active { c.bg_contrast } else { c.bg_base })
                                    .border(1.0, if active { c.bg_contrast } else { c.border_base })
                                    .on_press(move |w: &mut Window| {
                                        w.onboarding_set_derivation_option(
                                            id_for_click.clone(),
                                            ModelOptionValue::Select {
                                                choice: choice_id.clone(),
                                            },
                                        );
                                    })
                                    .child(
                                        text(choice.label.clone()).font(kit.ty.small_medium).color(
                                            if active { c.text_contrast } else { c.text_base },
                                        ),
                                    ),
                            );
                        }
                        opts_panel = opts_panel.child(
                            row()
                                .w_full()
                                .center_y()
                                .gap(12.0)
                                .child(
                                    text(option.label.clone())
                                        .font(kit.ty.small_medium)
                                        .color(c.text_muted)
                                        .grow(1.0),
                                )
                                .child(choices_row),
                        );
                    }
                    ModelOptionKind::Toggle { default } => {
                        let effective = match current_val {
                            Some(ModelOptionValue::Toggle { enabled }) => *enabled,
                            _ => *default,
                        };
                        let next_enabled = !effective;
                        let id_for_click = opt_id.clone();
                        opts_panel = opts_panel.child(
                            row()
                                .w_full()
                                .center_y()
                                .gap(12.0)
                                .child(
                                    text(option.label.clone())
                                        .font(kit.ty.small_medium)
                                        .color(c.text_muted)
                                        .grow(1.0),
                                )
                                .child(
                                    el().key(option_toggle_key(opt_id.as_str()))
                                        .role("button")
                                        .label(option.label.clone())
                                        .cursor(Cursor::Pointer)
                                        .px(10.0)
                                        .py(5.0)
                                        .radius(6.0)
                                        .fill(if effective { c.bg_contrast } else { c.bg_base })
                                        .border(
                                            1.0,
                                            if effective {
                                                c.bg_contrast
                                            } else {
                                                c.border_base
                                            },
                                        )
                                        .on_press(move |w: &mut Window| {
                                            w.onboarding_set_derivation_option(
                                                id_for_click.clone(),
                                                ModelOptionValue::Toggle {
                                                    enabled: next_enabled,
                                                },
                                            );
                                        })
                                        .child(
                                            text(if effective { "On" } else { "Off" })
                                                .font(kit.ty.small_medium)
                                                .color(if effective {
                                                    c.text_contrast
                                                } else {
                                                    c.text_base
                                                }),
                                        ),
                                ),
                        );
                    }
                    ModelOptionKind::Unknown => {}
                }
            }
            wrap = wrap.child(opts_panel);
        }
    }

    if let Some(error) = &window.onboarding.derivation_error {
        wrap = wrap.child(super::notice_banner(error.clone(), true, kit).key(ERROR_KEY));
    }

    wrap
}

fn featured_card(
    key: &'static str,
    title: &str,
    tag: &str,
    description: &str,
    selected: bool,
    kit: &Kit,
    on_press: impl Fn(&mut Window) + 'static,
) -> El {
    let c = &kit.c;
    col()
        .key(key)
        .role("button")
        .label(title.to_owned())
        .cursor(Cursor::Pointer)
        .padding(14.0)
        .gap(8.0)
        .radius(10.0)
        .fill(if selected { c.layer_02 } else { c.layer_01 })
        .border(
            if selected { 2.0 } else { 1.0 },
            if selected { c.bg_accent } else { c.border_base },
        )
        .hover_fill(c.hover)
        .on_press(on_press)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text(tag.to_owned())
                        .font(kit.ty.small_medium)
                        .color(if selected {
                            c.text_accent
                        } else {
                            c.text_faint
                        }),
                )
                .child(el().grow(1.0))
                .child(if selected {
                    icon(kit.glyph.check_small, 14.0).color(c.icon_accent)
                } else {
                    el().size(14.0, 14.0)
                }),
        )
        .child(
            text(title.to_owned())
                .font(kit.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            text(description.to_owned())
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap(),
        )
}

impl Window {
    pub(crate) fn onboarding_select_derivation(&mut self, errand: DerivationErrand) {
        if self.onboarding.derivation_saving.is_some() {
            return;
        }
        self.onboarding.derivation = errand;
        self.onboarding.derivation_follows = false;
        self.onboarding.derivation_error = None;
    }

    pub(crate) fn onboarding_set_derivation_option(
        &mut self,
        option_id: ModelOptionId,
        value: ModelOptionValue,
    ) {
        if self.onboarding.derivation_saving.is_some() {
            return;
        }
        if let DerivationErrand::Pinned(AgentSelection { options, .. }) =
            &mut self.onboarding.derivation
        {
            if let Some(existing) = options.iter_mut().find(|opt| opt.id == option_id) {
                existing.value = value;
            } else {
                options.push(ModelOptionSelection {
                    id: option_id,
                    value,
                });
            }
            self.onboarding.derivation_follows = false;
            self.onboarding.derivation_error = None;
        }
    }

    pub(crate) fn onboarding_confirm_derivation(&mut self) {
        let chosen = self.onboarding.derivation.clone();
        if self.onboarding.derivation_follows && chosen == self.model.settings().derivation.errand {
            self.onboarding.derivation_error = None;
            self.onboarding.step = super::OnboardingStep::WorkspaceRoots;
            return;
        }
        let request_id = self.settings.take_request_id();
        self.onboarding.derivation_saving = Some(request_id);
        self.onboarding.derivation_error = None;
        self.reply(vec![Ask::Runtime(RuntimeRequest::MutateSetting {
            request_id,
            mutation: Box::new(SettingMutation::DerivationErrand {
                value: Some(chosen),
            }),
        })]);
    }
}
