//! The unified Model Picker dialog: Provider/Model search list, catalog entry
//! details (warnings in their own boxes, advisories, prices, context window,
//! output limit, images), Model Options, and Approval Posture in plain words
//! read from the schema's descriptors (spec E7, E10, ADR-0084).
//!
//! Nothing applies until `"Use"` (`Return` anywhere is `"Use"`, `Esc` shuts
//! with nothing applied). In windows narrower than [`TWO_COLUMN_FLOOR`] points,
//! the two columns stack into one column.

use rune::{
    Cursor, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, icon, row, text, text_input,
};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner};
use shaman_client_model::chord::Key as ModelKey;
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::model_picker::{
    LOADING_MODELS, ModelPickerRow, NO_MODELS_FOUND, OptionRowView, PostureDimensionGroup,
    PostureSection, ReasoningCycle, UNKNOWN_POSTURE_UPDATE_NOTICE, compact_count,
    cycle_reasoning_effort, plain_links, price_category_words, price_glyph, price_table,
    remote_new_session_posture_update_notice,
};
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    ApprovalPosture, ModelAdvisorySeverity, ModelAvailability, ModelDescriptor, ModelId,
    ModelOptionId, ModelOptionValue, ProviderId, UpdateApprovalPostureRequest,
};

use super::{
    DialogFrame, MODEL_DIALOG_MAX_HEIGHT, MODEL_DIALOG_WIDTH, badge, bare, dialog, list_step,
};
use crate::chords::{bare_chord, button_label_with_key, format_chord};
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

/// What the Model Picker dialog is titled.
pub(crate) const TITLE: &str = "Choose model and posture";

/// Window width below which the Model Picker collapses from two columns into
/// one stacked column, in points (spec E7: "under about 640 points").
pub(crate) const TWO_COLUMN_FLOOR: f32 = 640.0;

/// Width of the left Models list column in two-column mode, in points.
const LIST_PANE_WIDTH: f32 = 340.0;

/// Maximum height of the Models list in single-column stacked mode, in points.
const STACKED_LIST_MAX_HEIGHT: f32 = 200.0;

/// Which interactive area inside the open Model Picker currently holds keyboard
/// focus, kept in sync by `on_focus_change` so arrow keys step the right control.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum ModelPickerFocus {
    #[default]
    Search,
    Option(usize),
    Posture(usize),
    Other,
}

/// Draws the Model Picker dialog into `layer`.
pub(super) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let c = &kit.c;
    let picker = window.model.model_picker();
    let outlook = window.model.outlook();
    let remote_name = outlook.remote_name();
    let target_unreachable = window.model.connection().is_unreachable(outlook);

    #[cfg(any(debug_assertions, test))]
    let narrow_preview = window.narrow_picker_preview;
    #[cfg(not(any(debug_assertions, test)))]
    let narrow_preview = false;

    let narrow = narrow_preview || window.layout_width < TWO_COLUMN_FLOOR;
    let max_width = if narrow_preview {
        560.0
    } else {
        MODEL_DIALOG_WIDTH
    };

    let list_pane = build_list_pane(window, kit, narrow);
    let detail_pane = build_detail_pane(window, kit, narrow, target_unreachable);

    let content = if narrow {
        col()
            .key("model-picker-stacked")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(list_pane)
            .child(detail_pane)
    } else {
        row()
            .key("model-picker-columns")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(list_pane)
            .child(detail_pane)
    };

    let can_apply = !target_unreachable && picker.can_apply();
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let enter_hint = format_chord(window.platform, bare_chord(ModelKey::Enter));
    let tab_hint = format_chord(window.platform, bare_chord(ModelKey::Tab));
    let left_hint = format_chord(window.platform, bare_chord(ModelKey::Left));
    let right_hint = format_chord(window.platform, bare_chord(ModelKey::Right));

    let footer = row()
        .key("model-picker-footer")
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .child(
            text(format!(
                "{tab_hint} options & posture · {left_hint}/{right_hint} value"
            ))
            .key("model-picker-hints")
            .font(kit.ty.small)
            .color(c.text_muted)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
        )
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .label_with(button_label_with_key("Cancel", esc_hint))
                .on_press(Window::close_model_picker)
                .build(kit)
                .key("model-picker-cancel"),
        )
        .child(
            Button::new("Use")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(!can_apply)
                .label_with(button_label_with_key("Use", enter_hint))
                .on_press(Window::apply_model_picker)
                .build(kit)
                .key("model-picker-use"),
        );

    dialog(
        DialogFrame {
            prefix: "model-picker",
            platform: window.platform,
            title: TITLE,
            outlook: remote_name,
            banner: crate::unreachable::dialog_banner(window, "model-picker", kit),
            max_width,
            max_height: MODEL_DIALOG_MAX_HEIGHT,
            height: Some(MODEL_DIALOG_MAX_HEIGHT),
            dismiss_disabled: false,
            dismiss: Window::close_model_picker,
            key_preview: Some(model_key),
            body: vec![content],
            footer: Some(footer),
        },
        kit,
        layer,
    );
}

fn build_list_pane(window: &Window, kit: &Kit, narrow: bool) -> El {
    let c = &kit.c;
    let picker = window.model.model_picker();
    let current = window.model.agent_selection();
    let rows = picker.rows(current);

    let active_key = rows.iter().find_map(|item| match item {
        ModelPickerRow::Model {
            model,
            selected: true,
            ..
        } => Some(model_row_key(&model.provider, &model.id)),
        ModelPickerRow::Error {
            provider,
            selected: true,
            ..
        }
        | ModelPickerRow::Unavailable {
            provider,
            selected: true,
            ..
        } => Some(retry_row_key(provider)),
        _ => None,
    });

    let mut search_field = text_input(&window.pickers.model_search, kit.ty.body)
        .key("model-picker-search")
        .label("Search models")
        .placeholder("Search models", c.text_faint)
        .color(c.text_base)
        .w_full()
        .min_w(0.0)
        .autofocus()
        .on_edit(|window: &mut Window| &mut window.pickers.model_search)
        .on_input_change(|window: &mut Window, _| {
            let query = window.pickers.model_search.text.clone();
            window.model.model_picker_mut().set_query(&query);
        })
        .on_focus_change(|window: &mut Window, focused: bool, _| {
            if focused {
                window.pickers.model_focus = ModelPickerFocus::Search;
            } else if window.pickers.model_focus == ModelPickerFocus::Search {
                window.pickers.model_focus = ModelPickerFocus::Other;
            }
        });
    if let Some(active_key) = active_key {
        search_field = search_field.active_descendant(active_key);
    }

    let search_box = row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(icon(kit.glyph.search, 14.0).color(c.icon_muted))
        .child(search_field);

    let mut pane = col().key("model-picker-list-pane").min_h(0.0).min_w(0.0);
    pane = if narrow {
        pane.w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
    } else {
        pane.w(LIST_PANE_WIDTH)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
    };
    pane = pane.child(search_box);

    if let Some(scope) = picker.provider_scope() {
        let name = picker.provider_display_name(scope);
        pane = pane.child(
            row()
                .key("model-picker-scope-note")
                .w_full()
                .px(12.0)
                .py(6.0)
                .fill(c.layer_02)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
                .child(
                    text(format!(
                        "This session is bound to {name}. Start a new session to use another provider."
                    ))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .min_w(0.0),
                ),
        );
    }

    let list_body = if picker.is_loading() {
        row()
            .key("model-picker-loading")
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .center_y()
            .child(Spinner::new().size(14.0).build(kit))
            .child(text(LOADING_MODELS).font(kit.ty.small).color(c.text_muted))
    } else if rows.is_empty() {
        row()
            .key("model-picker-empty")
            .w_full()
            .padding(16.0)
            .child(text(NO_MODELS_FOUND).font(kit.ty.small).color(c.text_muted))
    } else {
        let mut list = col().w_full().py(4.0).gap(2.0);
        for item in rows {
            list = list.child(model_list_row(item, kit));
        }
        list
    };

    let mut scroll = col()
        .key("model-picker-list")
        .role("listbox")
        .label("Models")
        .w_full()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list_body);
    scroll = if narrow {
        scroll.max_h(STACKED_LIST_MAX_HEIGHT)
    } else {
        scroll.grow(1.0)
    };
    pane.child(scroll)
}

fn model_list_row(item: ModelPickerRow<'_>, kit: &Kit) -> El {
    let c = &kit.c;
    match item {
        ModelPickerRow::Provider {
            provider,
            name,
            refreshing,
        } => {
            let label = if refreshing {
                format!("{name} · refreshing")
            } else {
                name.to_owned()
            };
            let mut header = row()
                .key(format!("model-picker-provider-{}", provider.as_str()))
                .w_full()
                .px(12.0)
                .pt(8.0)
                .pb(4.0)
                .gap(6.0)
                .center_y();
            if let Some(glyph) = shaman_icons::provider_glyph(provider.as_str()) {
                header = header.child(icons::glyph(glyph, 12.0, c.text_muted));
            }
            header.child(
                text(label)
                    .font(kit.ty.small_medium)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0),
            )
        }
        ModelPickerRow::Model {
            model,
            selected,
            current,
            unavailable,
        } => {
            let row_key = model_row_key(&model.provider, &model.id);
            let mut left = row()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(
                    text(model.display_name.clone())
                        .font(kit.ty.body)
                        .color(if unavailable {
                            c.text_faint
                        } else {
                            c.text_base
                        })
                        .truncate()
                        .min_w(0.0),
                );
            if current {
                left = left.child(badge("current", false, kit));
            }
            if model.is_default {
                left = left.child(badge("default", false, kit));
            }
            if unavailable {
                left = left.child(badge("unavailable", true, kit));
            }

            let mut trailing = row().gap(6.0).center_y();
            if model.details.has_warning() {
                trailing = trailing.child(
                    text("!")
                        .key(format!("{row_key}-warning"))
                        .font(kit.ty.small_medium)
                        .color(c.warning.fg),
                );
            }
            if let Some(category) = model.details.price_category {
                trailing = trailing.child(
                    text(price_glyph(category))
                        .key(format!("{row_key}-price"))
                        .font(kit.ty.small)
                        .color(if unavailable {
                            c.text_faint
                        } else {
                            c.text_muted
                        }),
                );
            }

            let mut item_el = row()
                .key(row_key)
                .role("option")
                .label(model.display_name.clone())
                .reveal_selected(selected)
                .w_full()
                .px(12.0)
                .py(7.0)
                .gap(8.0)
                .center_y()
                .child(left)
                .child(trailing);
            if selected {
                item_el = item_el.fill(c.layer_02);
            }
            if unavailable {
                item_el.aria_disabled(true)
            } else {
                let provider = model.provider.clone();
                let id = model.id.clone();
                item_el
                    .cursor(Cursor::Pointer)
                    .preserve_focus_on_press(true)
                    .on_press(move |window: &mut Window| {
                        window.model.model_picker_mut().select_model(&provider, &id);
                    })
            }
        }
        ModelPickerRow::Error {
            provider,
            name,
            message,
            selected,
        } => {
            let mut item_el = col()
                .key(retry_row_key(provider))
                .role("button")
                .label(format!("Retry {name}: {message}"))
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(2.0)
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(Window::retry_model_catalog)
                .child(
                    text(format!("Retry {name}: {message}"))
                        .font(kit.ty.small_medium)
                        .color(c.danger.fg)
                        .wrap()
                        .min_w(0.0),
                );
            if selected {
                item_el = item_el.fill(c.layer_02);
            }
            item_el
        }
        ModelPickerRow::Unavailable {
            provider,
            name,
            reason,
            message,
            fix,
            selected,
        } => {
            let headline = format!("Retry {name}: {} · {message}", reason.label());
            let mut item_el = col()
                .key(retry_row_key(provider))
                .role("button")
                .label(headline.clone())
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(3.0)
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(Window::retry_model_catalog)
                .child(
                    text(headline)
                        .font(kit.ty.small_medium)
                        .color(c.warning.fg)
                        .wrap()
                        .min_w(0.0),
                )
                .child(
                    text(fix.to_owned())
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .min_w(0.0),
                );
            if selected {
                item_el = item_el.fill(c.layer_02);
            }
            item_el
        }
    }
}

fn build_detail_pane(window: &Window, kit: &Kit, _narrow: bool, target_unreachable: bool) -> El {
    let c = &kit.c;
    let picker = window.model.model_picker();
    let mut inner = col().w_full().padding(16.0).gap(14.0).min_w(0.0);

    if let Some(model) = picker.focused_model() {
        inner = inner.child(model_details_section(model, kit));
        let options = picker.option_rows();
        if !options.is_empty() {
            inner = inner.child(model_options_section(
                &options,
                model.availability == ModelAvailability::Available && !target_unreachable,
                kit,
            ));
        }
    } else if picker.is_loading() {
        inner = inner.child(text(LOADING_MODELS).font(kit.ty.small).color(c.text_muted));
    }

    if let Some(posture) = picker.posture_section(window.model.settings()) {
        inner = inner.child(posture_section_view(&posture, target_unreachable, kit));
    }

    col()
        .key("model-picker-detail-pane")
        .grow(1.0)
        .shrink()
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(inner)
}

fn model_details_section(model: &ModelDescriptor, kit: &Kit) -> El {
    let c = &kit.c;
    let mut section = col()
        .key("model-picker-details")
        .w_full()
        .gap(8.0)
        .min_w(0.0);

    // Display name + relative price words.
    let mut head = row().w_full().gap(8.0).center_y().min_w(0.0).child(
        text(model.display_name.clone())
            .key("model-picker-detail-name")
            .font(kit.ty.ui_medium)
            .color(c.text_base)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if let Some(category) = model.details.price_category {
        head = head.child(
            text(format!(
                "{} · {} price",
                price_glyph(category),
                price_category_words(category)
            ))
            .key("model-picker-detail-price-category")
            .font(kit.ty.small)
            .color(c.text_muted),
        );
    }
    section = section.child(head);

    // Model id.
    section = section.child(
        text(model.id.to_string())
            .key("model-picker-detail-id")
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap()
            .min_w(0.0),
    );

    // Description.
    if !model.description.is_empty() {
        section = section.child(
            text(model.description.clone())
                .key("model-picker-detail-description")
                .font(kit.ty.body)
                .color(c.text_base)
                .wrap()
                .min_w(0.0),
        );
    }

    // Advisories: warnings in a box of their own; other advisories beneath.
    let mut warning_idx = 0usize;
    let mut info_idx = 0usize;
    for advisory in &model.details.advisories {
        let body_text = plain_links(&advisory.text);
        if advisory.severity == ModelAdvisorySeverity::Warning {
            let mut box_col = col()
                .key(format!("model-picker-warning-{warning_idx}"))
                .w_full()
                .padding(10.0)
                .gap(4.0)
                .radius(8.0)
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .min_w(0.0);
            if let Some(title) = &advisory.title {
                box_col = box_col.child(
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(text("!").font(kit.ty.small_medium).color(c.warning.fg))
                        .child(
                            text(title.clone())
                                .font(kit.ty.small_medium)
                                .color(c.warning.fg)
                                .wrap()
                                .min_w(0.0),
                        ),
                );
                box_col = box_col.child(
                    text(body_text)
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap()
                        .min_w(0.0),
                );
            } else {
                box_col = box_col.child(
                    row()
                        .gap(6.0)
                        .child(text("!").font(kit.ty.small_medium).color(c.warning.fg))
                        .child(
                            text(body_text)
                                .font(kit.ty.small)
                                .color(c.warning.fg)
                                .wrap()
                                .grow(1.0)
                                .min_w(0.0),
                        ),
                );
            }
            section = section.child(box_col);
            warning_idx += 1;
        } else {
            let mut info_col = col()
                .key(format!("model-picker-advisory-{info_idx}"))
                .w_full()
                .gap(2.0)
                .min_w(0.0);
            if let Some(title) = &advisory.title {
                info_col = info_col.child(
                    text(title.clone())
                        .font(kit.ty.small_medium)
                        .color(c.text_muted)
                        .wrap()
                        .min_w(0.0),
                );
            }
            info_col = info_col.child(
                text(body_text)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .min_w(0.0),
            );
            section = section.child(info_col);
            info_idx += 1;
        }
    }

    // Token prices table.
    if let Some(table) = price_table(&model.details) {
        let mut prices_el = col()
            .key("model-picker-prices")
            .w_full()
            .gap(4.0)
            .pt(4.0)
            .min_w(0.0)
            .child(
                text(table.heading)
                    .font(kit.ty.small_medium)
                    .color(c.text_muted),
            );
        if !table.tier_headers.is_empty() {
            let mut header_row = row().w_full().gap(12.0).child(el().w(110.0));
            for tier in table.tier_headers {
                header_row = header_row.child(
                    text(tier)
                        .font(kit.ty.small_medium)
                        .color(c.text_muted)
                        .grow(1.0),
                );
            }
            prices_el = prices_el.child(header_row);
        }
        for price_row in table.rows {
            let mut r = row().w_full().gap(12.0).child(
                text(price_row.label)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .w(110.0),
            );
            for cell in price_row.cells {
                r = r.child(text(cell).font(kit.ty.small).color(c.text_base).grow(1.0));
            }
            prices_el = prices_el.child(r);
        }
        section = section.child(prices_el);
    }

    // Context window, output limit, images.
    let mut specs: Vec<(&'static str, String)> = Vec::new();
    if let Some(tokens) = model.details.context_window_tokens {
        specs.push(("Context window", compact_count(tokens)));
    }
    if let Some(tokens) = model.details.output_limit_tokens {
        specs.push(("Output limit", compact_count(tokens)));
    }
    if let Some(accepts) = model.details.accepts_images {
        specs.push((
            "Images",
            if accepts { "Accepted" } else { "Not accepted" }.to_owned(),
        ));
    }
    if !specs.is_empty() {
        let mut limits = col()
            .key("model-picker-limits")
            .w_full()
            .gap(4.0)
            .pt(4.0)
            .min_w(0.0);
        for (label, value) in specs {
            limits = limits.child(
                row()
                    .w_full()
                    .gap(12.0)
                    .child(text(label).font(kit.ty.small).color(c.text_muted).w(110.0))
                    .child(text(value).font(kit.ty.small).color(c.text_base).grow(1.0)),
            );
        }
        section = section.child(limits);
    }

    section
}

fn model_options_section(options: &[OptionRowView], editable: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let mut section = col()
        .key("model-picker-options")
        .w_full()
        .gap(8.0)
        .pt(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .min_w(0.0);

    for (index, option) in options.iter().enumerate() {
        let mut choices_row = row().w_full().gap(6.0).wrap().min_w(0.0);
        for (choice_index, choice) in option.choices.iter().enumerate() {
            let can_press = editable && choice.available;
            let mut pill = row()
                .key(format!("model-picker-option-{index}-{choice_index}"))
                .role("radio")
                .label(choice.label.clone())
                .checked(choice.selected)
                .px(10.0)
                .py(5.0)
                .radius(6.0)
                .border(
                    1.0,
                    if choice.selected {
                        c.border_strong
                    } else {
                        c.border_base
                    },
                )
                .child(
                    text(choice.label.clone())
                        .font(if choice.selected {
                            kit.ty.small_medium
                        } else {
                            kit.ty.small
                        })
                        .color(if !choice.available {
                            c.text_faint
                        } else if choice.selected {
                            c.text_base
                        } else {
                            c.text_muted
                        }),
                );
            if choice.selected {
                pill = pill.fill(c.layer_02);
            }
            if !choice.available {
                pill = pill.aria_disabled(true);
            }
            if can_press {
                let option_id: ModelOptionId = option.id.clone();
                let value: ModelOptionValue = choice.value.clone();
                pill = pill
                    .cursor(Cursor::Pointer)
                    .preserve_focus_on_press(true)
                    .on_press(move |window: &mut Window| {
                        window
                            .model
                            .model_picker_mut()
                            .set_option_value(&option_id, value.clone());
                    });
            }
            choices_row = choices_row.child(pill);
        }

        let mut option_row = col()
            .key(format!("model-picker-option-{index}"))
            .role("radiogroup")
            .label(option.label.clone())
            .w_full()
            .gap(4.0)
            .padding(6.0)
            .radius(6.0)
            .min_w(0.0)
            .child(
                text(option.label.clone())
                    .font(kit.ty.small_medium)
                    .color(c.text_base),
            );
        if let Some(description) = &option.description {
            option_row = option_row.child(
                text(description.clone())
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .min_w(0.0),
            );
        }
        option_row = option_row.child(choices_row);
        if editable {
            option_row = option_row.focusable(true).on_focus_change(
                move |window: &mut Window, focused: bool, _| {
                    if focused {
                        window.pickers.model_focus = ModelPickerFocus::Option(index);
                    } else if window.pickers.model_focus == ModelPickerFocus::Option(index) {
                        window.pickers.model_focus = ModelPickerFocus::Other;
                    }
                },
            );
        }
        section = section.child(option_row);
    }

    section
}

fn posture_section_view(section: &PostureSection, target_unreachable: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let editable = section.editable && !target_unreachable;
    let mut container = col()
        .key("model-picker-posture")
        .w_full()
        .gap(8.0)
        .pt(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base)
        .min_w(0.0)
        .child(
            text("Approval posture")
                .font(kit.ty.small_medium)
                .color(c.text_base),
        );

    let show_dimension_labels = section.groups.len() > 1;
    for (group_index, group) in section.groups.iter().enumerate() {
        container = container.child(posture_group_view(
            group,
            group_index,
            show_dimension_labels,
            editable,
            kit,
        ));
    }

    if let Some(notice) = section.unknown_notice {
        container = container.child(
            text(notice)
                .key("model-picker-posture-unknown-notice")
                .font(kit.ty.small)
                .color(c.warning.fg)
                .wrap()
                .min_w(0.0),
        );
    }

    if let Some(notice) = &section.remote_update_notice {
        container = container.child(
            text(notice.clone())
                .key("model-picker-posture-remote-update-notice")
                .font(kit.ty.small)
                .color(c.warning.fg)
                .wrap()
                .min_w(0.0),
        );
    }

    container
}

fn posture_group_view(
    group: &PostureDimensionGroup,
    group_index: usize,
    show_label: bool,
    editable: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut group_col = col()
        .key(format!("model-picker-posture-{group_index}"))
        .role("radiogroup")
        .label(group.label)
        .w_full()
        .gap(4.0)
        .padding(4.0)
        .radius(6.0)
        .min_w(0.0);

    if show_label {
        group_col = group_col.child(text(group.label).font(kit.ty.small).color(c.text_muted));
    }

    for (row_index, choice) in group.rows.iter().enumerate() {
        let row_key = format!("model-picker-posture-row-{group_index}-{row_index}");
        let mark = if choice.from_setting {
            icon(kit.glyph.check, 12.0)
                .key(format!("{row_key}-tick"))
                .color(c.text_base)
        } else {
            el().w(12.0).h(12.0)
        };
        let headline = row()
            .w_full()
            .gap(8.0)
            .center_y()
            .min_w(0.0)
            .child(
                text(choice.words)
                    .key(format!("{row_key}-words"))
                    .font(if choice.overridden || choice.from_setting {
                        kit.ty.small_medium
                    } else {
                        kit.ty.small
                    })
                    .color(if editable { c.text_base } else { c.text_faint }),
            )
            .child(
                text(choice.native)
                    .key(format!("{row_key}-native"))
                    .font(kit.ty.small)
                    .color(c.text_faint),
            );
        let body = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(2.0)
            .child(headline)
            .child(
                text(choice.meaning)
                    .key(format!("{row_key}-meaning"))
                    .font(kit.ty.small)
                    .color(if editable { c.text_muted } else { c.text_faint })
                    .wrap()
                    .min_w(0.0),
            );
        let mut choice_el = row()
            .key(row_key)
            .role("radio")
            .label(format!("{}, {}", choice.words, choice.native))
            .description(choice.meaning)
            .checked(choice.overridden || choice.from_setting)
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .radius(6.0)
            .min_w(0.0)
            .child(mark)
            .child(body);
        if choice.overridden {
            // A fill marks an override, while a value the Setting gives is only ticked.
            choice_el = choice_el.fill(c.layer_02).border(1.0, c.border_strong);
        }
        if editable {
            let value = choice.value;
            choice_el = choice_el
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(move |window: &mut Window| {
                    window
                        .model
                        .model_picker_mut()
                        .choose_posture_override(value);
                });
        } else {
            choice_el = choice_el.aria_disabled(true);
        }
        group_col = group_col.child(choice_el);
    }

    if let Some(follow) = &group.follow_setting {
        let mark = if follow.active {
            icon(kit.glyph.check, 12.0)
                .key("model-picker-posture-follow-tick")
                .color(c.text_base)
        } else {
            el().w(12.0).h(12.0)
        };
        let mut label_row = row()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(8.0)
            .center_y()
            .child(
                text(follow.label.clone())
                    .key("model-picker-posture-follow-label")
                    .font(if follow.active {
                        kit.ty.small_medium
                    } else {
                        kit.ty.small
                    })
                    .color(if editable { c.text_base } else { c.text_faint }),
            );
        if let Some(words) = &follow.setting_words {
            label_row = label_row.child(
                text(words.clone())
                    .key("model-picker-posture-follow-words")
                    .font(kit.ty.small)
                    .color(if editable { c.text_muted } else { c.text_faint })
                    .truncate()
                    .min_w(0.0),
            );
        }
        let mut follow_el = row()
            .key("model-picker-posture-follow")
            .role("radio")
            .label(follow.label.clone())
            .checked(follow.active)
            .w_full()
            .px(8.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(6.0)
            .min_w(0.0)
            .child(mark)
            .child(label_row);
        if editable {
            follow_el = follow_el
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(|window: &mut Window| {
                    window
                        .model
                        .model_picker_mut()
                        .choose_posture_follow_setting();
                });
        } else {
            follow_el = follow_el.aria_disabled(true);
        }
        group_col = group_col.child(follow_el);
    }

    if editable {
        group_col = group_col.focusable(true).on_focus_change(
            move |window: &mut Window, focused: bool, _| {
                if focused {
                    window.pickers.model_focus = ModelPickerFocus::Posture(group_index);
                } else if window.pickers.model_focus == ModelPickerFocus::Posture(group_index) {
                    window.pickers.model_focus = ModelPickerFocus::Other;
                }
            },
        );
    }

    group_col
}

fn model_row_key(provider: &ProviderId, model: &ModelId) -> String {
    format!(
        "model-picker-model-{}-{}",
        provider.as_str(),
        model.as_str()
    )
}

fn retry_row_key(provider: &ProviderId) -> String {
    format!("model-picker-retry-{}", provider.as_str())
}

/// Keys while the Model Picker stands open (spec E10):
/// - Esc shuts with nothing applied.
/// - Return anywhere is `"Use"` (except on a Retry row from search, which asks
///   the Provider again).
/// - From the search field: list keys (`↑`/`↓`, `⌃N`/`⌃P` on Mac) and
///   `PageUp`/`PageDown` move through the Models.
/// - From a Model Option row or posture group (reached by `Tab`): arrows step
///   the value.
fn model_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.close_model_picker();
        }
        return true;
    }
    let focus = if window.pickers.model_search.focused {
        ModelPickerFocus::Search
    } else {
        window.pickers.model_focus
    };
    if bare(ev.mods) && ev.key == Key::Enter {
        if !tx.key_repeat() {
            if focus == ModelPickerFocus::Search && window.model.model_picker().is_retry_selected()
            {
                window.retry_model_catalog();
            } else if window.model.model_picker().can_apply() {
                window.apply_model_picker();
            }
        }
        return true;
    }

    match focus {
        ModelPickerFocus::Search => {
            if let Some(step) = list_step(window.platform, ev) {
                window.model.model_picker_mut().move_selection(step);
                return true;
            }
            if bare(ev.mods) {
                match ev.key {
                    Key::PageUp => {
                        window.model.model_picker_mut().move_selection(-8);
                        return true;
                    }
                    Key::PageDown => {
                        window.model.model_picker_mut().move_selection(8);
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }
        ModelPickerFocus::Option(index) => {
            let delta = arrow_step(window.platform, ev);
            if let Some(delta) = delta {
                window.model.model_picker_mut().step_option(index, delta);
                return true;
            }
            false
        }
        ModelPickerFocus::Posture(group_index) => {
            let delta = arrow_step(window.platform, ev);
            if let Some(delta) = delta {
                let settings = window.model.settings().clone();
                window
                    .model
                    .model_picker_mut()
                    .step_posture(group_index, delta, &settings);
                return true;
            }
            false
        }
        ModelPickerFocus::Other => false,
    }
}

fn arrow_step(platform: crate::platform::Platform, ev: &KeyEvent) -> Option<isize> {
    if bare(ev.mods) {
        match ev.key {
            Key::Left | Key::Up => return Some(-1),
            Key::Right | Key::Down => return Some(1),
            _ => {}
        }
    }
    list_step(platform, ev)
}

impl Window {
    /// Opens the unified Model Picker dialog (`⇧⌘M` / `Ctrl+Shift+M`, `/models`,
    /// `/options`, `/posture`, or pressing the under-composer reading).
    pub(crate) fn open_model_picker(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        if self.model.open().route().is_none() && self.model.provisional().is_some() {
            return;
        }
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.pickers.workspace_menu = None;
        self.model.workspace_picker_mut().close();
        self.model.worktree_picker_mut().close();
        self.model.directory_browser_mut().close();
        self.model.close_subagent_picker();

        let current = self.model.agent_selection().cloned();
        let open_snapshot = self.model.open().snapshot();
        let in_open_session = open_snapshot.is_some();
        let request = if in_open_session {
            let provider_scope = current.as_ref().map(|selection| selection.provider.clone());
            let session_posture = open_snapshot.and_then(|snap| snap.session.approval_posture);
            self.model.model_picker_mut().open(
                current.as_ref(),
                provider_scope,
                session_posture,
                true,
            )
        } else {
            let landing_posture = self.model.landing_approval_posture();
            self.model
                .model_picker_mut()
                .open_landing(current.as_ref(), landing_posture)
        };
        self.composer.focused = false;
        self.pickers.model_search = TextEdit::new("");
        self.pickers.model_search.focused = true;
        self.pickers.model_focus = ModelPickerFocus::Search;
        self.reply(vec![Ask::Runtime(RuntimeRequest::ListModels(request))]);
    }

    /// Shuts the Model Picker with nothing applied and returns focus to the composer.
    pub(crate) fn close_model_picker(&mut self) {
        self.close_pickers_and_focus_composer();
    }

    /// Retries loading the Model Catalog from an unavailable/failed Provider row.
    pub(crate) fn retry_model_catalog(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let request = self.model.model_picker_mut().begin_retry();
        self.reply(vec![Ask::Runtime(RuntimeRequest::ListModels(request))]);
    }

    /// Commits staged Model, Model Options, and/or Approval Posture choices on `"Use"`.
    pub(crate) fn apply_model_picker(&mut self) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let Some(applied) = self.model.model_picker_mut().apply() else {
            return;
        };
        self.pickers.model_search.focused = false;
        self.pickers.model_focus = ModelPickerFocus::Search;
        self.set_model_focus(shaman_client_model::keys::FocusedSurface::Main);
        self.composer.focused = true;

        let mut asks = Vec::new();
        if let Some(selection) = applied.selection {
            let outcome = self.apply(ClientEvent::Reader(ReaderAct::ChooseAgentSelection(
                selection,
            )));
            asks.extend(owed::owed(outcome));
        }
        if let Some(posture_request) = applied.posture
            && let Some(session) = self.model.open().reference().cloned()
        {
            self.send_posture_update(session, posture_request, &mut asks);
        } else if let Some(landing_posture) = applied.landing_posture
            && self.model.open().reference().is_none()
        {
            self.model.set_landing_approval_posture(landing_posture);
        }
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Cycles the current Model's unique Reasoning Effort option (`⌘T` / `Ctrl+T`).
    pub(crate) fn cycle_reasoning_effort(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        let Some(model) = self.model.current_model_descriptor().cloned() else {
            self.model
                .say("No concrete model is loaded yet; use /models to choose one".to_owned());
            return;
        };
        let current = self.model.agent_selection().cloned();
        match cycle_reasoning_effort(&model, current.as_ref()) {
            ReasoningCycle::Advanced(selection) => {
                self.apply_and_reply(ClientEvent::Reader(ReaderAct::ChooseAgentSelection(
                    selection,
                )));
            }
            ReasoningCycle::Unavailable(reason) => {
                self.model.say(reason);
            }
        }
    }

    /// Cycles the Approval Posture (`⌘G` / `Ctrl+G`) in the open Session or on
    /// the Landing.
    pub(crate) fn cycle_approval_posture(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        let Some(session) = self.model.open().reference().cloned() else {
            if self.model.provisional().is_some() {
                self.model.say(
                    "This session has not started yet, so its approval posture cannot be changed"
                        .to_owned(),
                );
                return;
            }
            let Some(provider) = self.model.landing_posture_provider() else {
                self.model
                    .say("No provider is selected to change its approval posture".to_owned());
                return;
            };
            if self
                .model
                .model_picker()
                .remote_lacks_new_session_posture(&provider)
            {
                if let Some(remote) = self.model.outlook().remote_name() {
                    self.model
                        .say(remote_new_session_posture_update_notice(remote));
                }
                return;
            }
            let Some(current) = self
                .model
                .landing_approval_posture()
                .filter(|posture| posture.provider() == provider)
                .or_else(|| self.model.landing_setting_posture(&provider))
            else {
                self.model
                    .say("This provider does not report an approval posture".to_owned());
                return;
            };
            let next = current.cycle_primary();
            if next == ApprovalPosture::Unknown || !next.is_known() {
                self.model.say(UNKNOWN_POSTURE_UPDATE_NOTICE.to_owned());
                return;
            }
            self.model.set_landing_approval_posture(Some(next));
            self.model.clear_composer_line();
            return;
        };
        let Some(posture) = self
            .model
            .open()
            .snapshot()
            .and_then(|snap| snap.session.approval_posture)
        else {
            self.model
                .say("This session's provider does not report an approval posture".to_owned());
            return;
        };
        let next = posture.value.cycle_primary();
        if next == ApprovalPosture::Unknown || !next.is_known() {
            self.model.say(UNKNOWN_POSTURE_UPDATE_NOTICE.to_owned());
            return;
        }
        let mut asks = Vec::new();
        self.send_posture_update(
            session,
            UpdateApprovalPostureRequest {
                posture: Some(next),
            },
            &mut asks,
        );
        self.reply(asks);
    }

    /// Resends a failed Approval Posture update from `"Try again"` under the composer.
    pub(crate) fn retry_approval_posture(&mut self) {
        if self.refuse_if_unreachable() {
            return;
        }
        let Some((session, request)) = self.model.retry_posture_request() else {
            return;
        };
        let mut asks = Vec::new();
        self.send_posture_update(session, request, &mut asks);
        self.reply(asks);
    }

    fn send_posture_update(
        &mut self,
        session: shaman_protocol::SessionReference,
        request: UpdateApprovalPostureRequest,
        asks: &mut Vec<Ask>,
    ) {
        self.model
            .note_posture_update_started(session.clone(), request.clone());
        asks.push(Ask::Runtime(RuntimeRequest::UpdateApprovalPosture {
            session,
            request,
        }));
    }
}
