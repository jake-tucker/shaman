//! The unified Model Picker dialog: Provider/Model search list, catalog entry
//! details (warnings in their own boxes, advisories, prices, context window,
//! output limit, images), Model Options, and Approval Posture in plain words
//! read from the schema's descriptors (spec E7, E10, ADR-0084).
//!
//! Nothing applies until `"Use"` (`Return` anywhere is `"Use"`, `Esc` shuts
//! with nothing applied). In windows narrower than [`TWO_COLUMN_FLOOR`] points,
//! the two columns stack into one column.

use rune::{
    Cursor, El, Key, KeyEvent, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text,
    text_input,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, FieldMetrics, IconButton, IconButtonVariant, Kit,
    SegmentedMetrics, Spinner,
};
use shaman_client_model::chord::{Chord, Key as ModelKey, Modifiers};
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::model_picker::{
    LOADING_MODELS, ModelPickerPurpose, ModelPickerRow, NO_MODELS_FOUND, OptionRowView,
    PostureDimensionGroup, PostureSection, ReasoningCycle, compact_count, cycle_reasoning_effort,
    plain_links, price_category_words, price_glyph, price_table,
};
use shaman_client_runtime::{RuntimeRequest, owed};
use shaman_protocol::{
    AgentSelection, ModelAdvisorySeverity, ModelAvailability, ModelDescriptor, ModelId,
    ModelOptionId, ModelOptionValue, ProviderId, UpdateApprovalPostureRequest,
};

use super::{MODEL_DIALOG_MAX_HEIGHT, MODEL_DIALOG_WIDTH, bare, list_step};
use crate::chords::{bare_chord, format_chord, matches as matches_chord, tooltip_with_chord};
use crate::icons;
use crate::run::Ask;
use crate::window::Window;

/// What the Model Picker dialog is titled.
pub(crate) const TITLE: &str = "Agent";

/// Window width below which the Model Picker collapses from two columns into
/// one stacked column, in points (spec E7: "under about 640 points").
pub(crate) const TWO_COLUMN_FLOOR: f32 = 640.0;

/// Width of the left Models list column in two-column mode, in points.
const LIST_PANE_WIDTH: f32 = 300.0;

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
    let outlook = picker.active_outlook();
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

    let can_apply = !target_unreachable && picker.can_apply();
    let esc_hint = format_chord(window.platform, bare_chord(ModelKey::Esc));
    let apply_hint = format_chord(
        window.platform,
        Chord::new(ModelKey::Enter, Modifiers::PRIMARY),
    );
    let use_label = match picker.focused_model() {
        Some(model) => format!("Use {}", model.display_name),
        None => "Use".to_owned(),
    };

    let footer = row()
        .key("model-picker-footer")
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(
            text(format!(
                "type to search · {apply_hint} use · {} close",
                esc_hint.to_lowercase()
            ))
            .key("model-picker-hints")
            .font(kit.ty.small)
            .color(c.text_faint)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
        )
        .child(
            Button::new("Cancel")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(Window::close_model_picker)
                .build(kit)
                .key("model-picker-cancel"),
        )
        .child(
            Button::new(use_label)
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(!can_apply)
                .on_press(Window::apply_model_picker)
                .build(kit)
                .key("model-picker-use"),
        );

    let mut head_left = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(TITLE)
                .key("model-picker-title")
                .font(kit.ty.body_medium)
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        );
    if let Some(remote) = remote_name {
        head_left = head_left.child(
            text(format!("{} {remote}", crate::band::ON))
                .key("model-picker-outlook")
                .font(kit.ty.small)
                .color(c.text_muted)
                .truncate()
                .min_w(0.0),
        );
    }

    let close_button = IconButton::new(kit.glyph.close)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Regular)
        .label("Close")
        .on_press(Window::close_model_picker)
        .build(kit)
        .key("model-picker-close")
        .help(tooltip_with_chord("Close", &esc_hint))
        .shortcut_hint(esc_hint);

    let header = row()
        .key("model-picker-header")
        .w_full()
        .h(44.0)
        .pl(16.0)
        .pr(8.0)
        .gap(8.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(head_left)
        .child(close_button);

    let body = if narrow {
        col()
            .key("model-picker-stacked")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(list_pane)
            .child(detail_pane)
            .child(footer)
    } else {
        let right = col()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h_full()
            .min_h(0.0)
            .child(detail_pane)
            .child(footer);
        row()
            .key("model-picker-columns")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .min_w(0.0)
            .child(list_pane)
            .child(right)
    };

    let panel = col()
        .key("model-picker-dialog")
        .role("dialog")
        .label(TITLE)
        .w_full()
        .max_w(max_width)
        .h(MODEL_DIALOG_MAX_HEIGHT)
        .max_h(MODEL_DIALOG_MAX_HEIGHT)
        .shrink()
        .min_h(0.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.bg_base)
        .child(header)
        .children(crate::unreachable::dialog_banner(
            window,
            outlook,
            "model-picker",
            kit,
        ))
        .child(
            col()
                .key("model-picker-body")
                .w_full()
                .grow(1.0)
                .shrink()
                .min_h(0.0)
                .child(body),
        );
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, Window::close_model_picker)
        .modal_click_outside(true)
        .on_key_preview(model_key);

    layer.push(
        el().key("model-picker-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("model-picker-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(16.0)
            .center()
            .child(panel),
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

    // Workaround over Rune at rev `07bf8c5`: `rune_kit::TextInput` keys its inner editor `"input"`
    // rather than propagating the caller's key to the focused `text_input`, whereas our keyboard
    // focus contract keys the editor itself `"model-picker-search"`. Painting the exact same
    // `FieldMetrics` shell directly keeps the visual parity of `TextInput` and the focus key.
    let fm = kit.metrics.field.unwrap_or_else(|| FieldMetrics::kit(kit));
    let mut search_field = text_input(&window.pickers.model_search, kit.ty.ui_compact)
        .single_line()
        .key("model-picker-search")
        .label("Search models")
        .placeholder("Search models", c.text_faint)
        .color(c.text_base)
        .caret(c.text_base, kit.selection())
        .grow(1.0)
        .shrink()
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

    let search_shell = row()
        .role("textbox")
        .w_full()
        .h(fm.height)
        .px(fm.padding_x)
        .gap(6.0)
        .center_y()
        .radius(fm.radius)
        .fill(c.bg_base)
        .child(
            icon(kit.glyph.search, 16.0)
                .color(c.icon_muted)
                .a11y_hidden(),
        )
        .child(search_field);
    let search_shell = if window.pickers.model_search.focused {
        search_shell.outline(fm.focus_width, fm.focus_offset, c.border_focus)
    } else {
        search_shell.border(1.0, c.border_base)
    };
    let search_box = col().w_full().padding(8.0).child(search_shell);

    let mut pane = col()
        .key("model-picker-list-pane")
        .fill(c.layer_01)
        .min_h(0.0)
        .min_w(0.0);
    pane = if narrow {
        pane.w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
    } else {
        pane.w(LIST_PANE_WIDTH)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], c.border_muted)
    };
    pane = pane.child(search_box);

    let scope_note = picker.provider_scope().map(|scope| {
        let name = picker.provider_display_name(scope);
        row()
            .key("model-picker-scope-note")
            .w_full()
            .px(8.0)
            .pt(10.0)
            .child(
                text(format!(
                    "This session is bound to {name}. Start a new session to use another provider."
                ))
                .font(kit.ty.small)
                .color(c.text_faint)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
            )
    });

    let list_body = if picker.is_loading() {
        col()
            .w_full()
            .child(
                row()
                    .key("model-picker-loading")
                    .w_full()
                    .px(8.0)
                    .py(10.0)
                    .gap(8.0)
                    .center_y()
                    .child(Spinner::new().size(14.0).build(kit))
                    .child(text(LOADING_MODELS).font(kit.ty.small).color(c.text_muted)),
            )
            .children(scope_note)
    } else if rows.is_empty() {
        col()
            .w_full()
            .child(
                row()
                    .key("model-picker-empty")
                    .w_full()
                    .px(8.0)
                    .py(8.0)
                    .child(text(NO_MODELS_FOUND).font(kit.ty.ui).color(c.text_faint)),
            )
            .children(scope_note)
    } else {
        let mut list = col().w_full().gap(1.0);
        for item in rows {
            list = list.child(model_list_row(item, kit));
        }
        list.children(scope_note)
    };

    let mut scroll = col()
        .key("model-picker-list")
        .role("listbox")
        .label("Models")
        .w_full()
        .px(6.0)
        .pb(8.0)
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

fn row_tag(said: &str, kit: &Kit) -> El {
    text(said.to_owned())
        .font(kit.ty.small)
        .color(kit.c.text_faint)
}

fn model_list_row(item: ModelPickerRow<'_>, kit: &Kit) -> El {
    let c = &kit.c;
    match item {
        ModelPickerRow::Provider {
            provider,
            name,
            glyph,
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
                .px(8.0)
                .pt(8.0)
                .pb(3.0)
                .gap(6.0)
                .center_y();
            if let Some(glyph) = glyph {
                header = header.child(icons::glyph(glyph, 12.0, c.text_accent));
            }
            header.child(
                text(label)
                    .font(kit.ty.small_medium)
                    .color(c.text_accent)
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
                .gap(8.0)
                .center_y()
                .child(
                    text(model.display_name.clone())
                        .font(kit.ty.ui_medium)
                        .color(if unavailable {
                            c.text_faint
                        } else {
                            c.text_base
                        })
                        .truncate()
                        .min_w(0.0),
                );
            if current {
                left = left.child(row_tag("current", kit));
            }
            if model.is_default {
                left = left.child(row_tag("default", kit));
            }
            if unavailable {
                left = left.child(row_tag("unavailable", kit));
            }

            let mut item_el = row()
                .key(row_key.clone())
                .role("option")
                .label(model.display_name.clone())
                .reveal_selected(selected)
                .w_full()
                .h(30.0)
                .pl(26.0)
                .pr(8.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.sm)
                .child(left);
            if model.details.has_warning() {
                item_el = item_el.child(
                    text("!")
                        .key(format!("{row_key}-warning"))
                        .font(kit.ty.ui_medium)
                        .color(c.warning.icon),
                );
            }
            item_el = item_el.child(row().w(34.0).children(model.details.price_category.map(
                |category| {
                    text(price_glyph(category))
                        .key(format!("{row_key}-price"))
                        .font(kit.ty.small)
                        .color(if unavailable {
                            c.text_faint
                        } else {
                            c.text_muted
                        })
                },
            )));
            if selected {
                item_el = item_el.fill(c.layer_03);
            }
            if unavailable {
                item_el.aria_disabled(true)
            } else {
                let provider = model.provider.clone();
                let id = model.id.clone();
                kit.interactive(item_el)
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
                .px(8.0)
                .py(5.0)
                .gap(2.0)
                .radius(kit.radius.sm)
                .child(
                    text(format!("Retry {name}: {message}"))
                        .font(kit.ty.ui)
                        .color(c.danger.icon)
                        .wrap()
                        .min_w(0.0),
                );
            if selected {
                item_el = item_el.fill(c.layer_03);
            }
            kit.interactive(item_el)
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(Window::retry_model_catalog)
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
                .px(8.0)
                .py(5.0)
                .gap(2.0)
                .radius(kit.radius.sm)
                .child(
                    text(headline)
                        .font(kit.ty.ui)
                        .color(c.danger.icon)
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
                item_el = item_el.fill(c.layer_03);
            }
            kit.interactive(item_el)
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(Window::retry_model_catalog)
        }
    }
}

fn build_detail_pane(window: &Window, kit: &Kit, _narrow: bool, target_unreachable: bool) -> El {
    let c = &kit.c;
    let picker = window.model.model_picker();
    let mut inner = col().w_full().padding(16.0).gap(10.0).min_w(0.0);
    let mut has_above = false;

    if let Some(model) = picker.focused_model() {
        let glyph = picker.provider_glyph(&model.provider);
        inner = inner.child(model_details_section(model, glyph, kit));
        has_above = true;
        let options = picker.option_rows();
        if !options.is_empty() {
            inner = inner
                .child(el().w_full().h(1.0).fill(c.border_muted).a11y_hidden())
                .child(model_options_section(
                    &options,
                    model.availability == ModelAvailability::Available && !target_unreachable,
                    kit,
                ));
        }
    } else if picker.is_loading() {
        inner = inner.child(text(LOADING_MODELS).font(kit.ty.small).color(c.text_muted));
        has_above = true;
    }

    if let Some(posture) = picker.posture_section(window.model.settings()) {
        if has_above {
            inner = inner.child(el().w_full().h(1.0).fill(c.border_muted).a11y_hidden());
        }
        inner = inner.child(posture_section_view(
            &posture,
            picker.in_open_session(),
            target_unreachable,
            kit,
        ));
    }

    col()
        .key("model-picker-detail-pane")
        .grow(1.0)
        .shrink()
        .min_h(0.0)
        .min_w(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(inner)
}

fn fact_row(label: impl Into<String>, value: El, kit: &Kit) -> El {
    row()
        .w_full()
        .gap(8.0)
        .min_w(0.0)
        .child(
            row().w(120.0).child(
                text(label.into())
                    .font(kit.ty.small)
                    .color(kit.c.text_faint)
                    .truncate()
                    .min_w(0.0),
            ),
        )
        .child(row().grow(1.0).min_w(0.0).child(value))
}

fn model_details_section(model: &ModelDescriptor, glyph: Option<char>, kit: &Kit) -> El {
    let c = &kit.c;
    let mut section = col()
        .key("model-picker-details")
        .w_full()
        .gap(10.0)
        .min_w(0.0);

    // Provider glyph + Model name + Model id on ONE horizontal line, description right below.
    let mut title_row = row().w_full().gap(8.0).center_y().min_w(0.0);
    if let Some(glyph) = glyph {
        title_row = title_row.child(icons::glyph(glyph, 14.0, c.icon_base));
    }
    title_row = title_row
        .child(
            text(model.display_name.clone())
                .key("model-picker-detail-name")
                .font(kit.ty.body_medium)
                .color(c.text_base),
        )
        .child(
            text(model.id.to_string())
                .key("model-picker-detail-id")
                .font(kit.ty.mono)
                .color(c.text_faint)
                .truncate()
                .min_w(0.0),
        );
    let mut head_col = col().w_full().gap(2.0).min_w(0.0).child(title_row);
    if !model.description.is_empty() {
        head_col = head_col.child(
            text(model.description.clone())
                .key("model-picker-detail-description")
                .font(kit.ty.ui)
                .color(c.text_muted)
                .wrap()
                .min_w(0.0),
        );
    }
    section = section.child(head_col);

    // Advisories: warnings in a box of their own; other advisories beneath.
    let mut warning_idx = 0usize;
    let mut info_idx = 0usize;
    for advisory in &model.details.advisories {
        let body_text = plain_links(&advisory.text);
        if advisory.severity == ModelAdvisorySeverity::Warning {
            let content = if let Some(title) = &advisory.title {
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(title.clone())
                            .font(kit.ty.small_medium)
                            .color(c.warning.fg)
                            .wrap()
                            .min_w(0.0),
                    )
                    .child(
                        text(body_text)
                            .font(kit.ty.ui)
                            .color(c.text_base)
                            .wrap()
                            .min_w(0.0),
                    )
            } else {
                col().grow(1.0).min_w(0.0).child(
                    text(body_text)
                        .font(kit.ty.ui)
                        .color(c.text_base)
                        .wrap()
                        .min_w(0.0),
                )
            };
            section = section.child(
                row()
                    .key(format!("model-picker-warning-{warning_idx}"))
                    .w_full()
                    .px(10.0)
                    .py(7.0)
                    .gap(8.0)
                    .radius(kit.radius.md)
                    .fill(c.warning.bg)
                    .min_w(0.0)
                    .child(text("!").font(kit.ty.ui_medium).color(c.warning.icon))
                    .child(content),
            );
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

    // Compact facts block: Price, Token prices, Context window / Output limit, Images.
    let mut facts = col().w_full().gap(3.0).min_w(0.0);
    let mut any_fact = false;

    if let Some(category) = model.details.price_category {
        any_fact = true;
        facts = facts.child(fact_row(
            "Price",
            text(format!(
                "{} · {}",
                price_glyph(category),
                price_category_words(category)
            ))
            .key("model-picker-detail-price-category")
            .font(kit.ty.small)
            .color(c.text_muted)
            .wrap()
            .min_w(0.0),
            kit,
        ));
    }

    if let Some(table) = price_table(&model.details) {
        any_fact = true;
        let prices_el = if table.tier_headers.len() <= 1 {
            let summary = table
                .rows
                .iter()
                .filter_map(|r| {
                    let cell = r.cells.first()?;
                    Some(format!("{} {cell}", r.label))
                })
                .collect::<Vec<_>>()
                .join(" · ");
            fact_row(
                table.heading,
                text(summary)
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .wrap()
                    .min_w(0.0),
                kit,
            )
            .key("model-picker-prices")
        } else {
            let mut multi = col()
                .key("model-picker-prices")
                .w_full()
                .gap(3.0)
                .min_w(0.0);
            for (tier_idx, tier) in table.tier_headers.iter().enumerate() {
                let label = if tier_idx == 0 {
                    table.heading.clone()
                } else {
                    String::new()
                };
                let parts = table
                    .rows
                    .iter()
                    .filter_map(|r| {
                        let cell = r.cells.get(tier_idx)?;
                        Some(format!("{} {cell}", r.label))
                    })
                    .collect::<Vec<_>>()
                    .join(" · ");
                multi = multi.child(fact_row(
                    label,
                    text(format!("{tier}: {parts}"))
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap()
                        .min_w(0.0),
                    kit,
                ));
            }
            multi
        };
        facts = facts.child(prices_el);
    }

    let mut limits = col()
        .key("model-picker-limits")
        .w_full()
        .gap(3.0)
        .min_w(0.0);
    let mut any_limit = false;
    match (
        model.details.context_window_tokens,
        model.details.output_limit_tokens,
    ) {
        (Some(ctx), Some(out)) => {
            any_limit = true;
            limits = limits.child(fact_row(
                "Context window",
                text(format!(
                    "{} · Output limit {}",
                    compact_count(ctx),
                    compact_count(out)
                ))
                .font(kit.ty.small)
                .color(c.text_muted)
                .wrap()
                .min_w(0.0),
                kit,
            ));
        }
        (Some(ctx), None) => {
            any_limit = true;
            limits = limits.child(fact_row(
                "Context window",
                text(compact_count(ctx))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                kit,
            ));
        }
        (None, Some(out)) => {
            any_limit = true;
            limits = limits.child(fact_row(
                "Output limit",
                text(compact_count(out))
                    .font(kit.ty.small)
                    .color(c.text_muted),
                kit,
            ));
        }
        (None, None) => {}
    }
    if let Some(accepts) = model.details.accepts_images {
        any_limit = true;
        limits = limits.child(fact_row(
            "Images",
            text(if accepts { "Accepted" } else { "Not accepted" })
                .font(kit.ty.small)
                .color(c.text_muted),
            kit,
        ));
    }
    if any_limit {
        any_fact = true;
        facts = facts.child(limits);
    }
    if any_fact {
        section = section.child(facts);
    }

    section
}

fn model_options_section(options: &[OptionRowView], editable: bool, kit: &Kit) -> El {
    let c = &kit.c;
    // Workaround over Rune at rev `07bf8c5`: `rune_kit::SegmentedControl` hard-codes `.focus_group()`
    // and `.focusable(true)` segments with fixed `"segment{i}"` keys. Nesting it inside our
    // Tab-ordered option rows would add inner Tab stops and overwrite per-choice keys, so we paint
    // the exact same track and spring indicator directly over `SegmentedMetrics` (as `settings.rs`
    // does). Goes away once `SegmentedControl` supports non-focusable segments with caller keys.
    let m = kit
        .metrics
        .segmented
        .unwrap_or_else(|| SegmentedMetrics::kit(kit));
    let inner_h = m.height - 2.0 * m.inset;
    let inner_r = (m.radius - m.inset).max(0.0);
    let seg_font = TextStyle {
        line_height: 13.0,
        ..kit.ty.ui
    };

    let mut section = col()
        .key("model-picker-options")
        .w_full()
        .gap(8.0)
        .min_w(0.0)
        .child(
            text("Model options")
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        );

    for (index, option) in options.iter().enumerate() {
        let selected_idx = option.choices.iter().position(|choice| choice.selected);
        let mut track = row()
            .equal_columns(option.choices.len().max(1))
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .h(m.height)
            .center_y()
            .radius(m.radius)
            .fill(c.layer_01)
            .padding(m.inset)
            .gap(m.gap)
            .box_shadow(rune::Shadow {
                spread: 0.5,
                color: c.border_base,
                ..Default::default()
            });
        if let Some(sel) = selected_idx {
            track = track.child(
                el().key("indicator")
                    .grid_cell(sel)
                    .h(inner_h)
                    .radius(inner_r)
                    .fill(c.bg_base)
                    .box_shadow(rune::Shadow {
                        spread: 0.5,
                        color: c.border_strong,
                        ..Default::default()
                    })
                    .token_motion(kit.motion.control)
                    .a11y_hidden(),
            );
        }

        for (choice_index, choice) in option.choices.iter().enumerate() {
            let can_press = editable && choice.available;
            let ink = if !choice.available {
                c.text_faint
            } else if choice.selected {
                c.text_base
            } else {
                c.text_muted
            };
            let label = text(choice.label.clone())
                .font(seg_font)
                .color(ink)
                .truncate();
            let mut seg = row()
                .key(format!("model-picker-option-{index}-{choice_index}"))
                .role("radio")
                .label(choice.label.clone())
                .checked(choice.selected)
                .grid_cell(choice_index)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .h(inner_h)
                .px(m.padding_x)
                .center()
                .radius(inner_r)
                .child(if can_press && !choice.selected {
                    label.group_color(c.text_base)
                } else {
                    label
                });
            if !choice.available {
                seg = seg.aria_disabled(true);
            }
            if can_press {
                if !choice.selected {
                    seg = kit.interactive(seg);
                }
                let option_id: ModelOptionId = option.id.clone();
                let value: ModelOptionValue = choice.value.clone();
                seg = seg
                    .cursor(Cursor::Pointer)
                    .preserve_focus_on_press(true)
                    .on_press(move |window: &mut Window| {
                        window
                            .model
                            .model_picker_mut()
                            .set_option_value(&option_id, value.clone());
                    });
            }
            track = track.child(seg);
        }

        let mut option_row = row()
            .key(format!("model-picker-option-{index}"))
            .role("radiogroup")
            .label(option.label.clone())
            .w_full()
            .gap(12.0)
            .center_y()
            .radius(m.radius)
            .min_w(0.0)
            .child(
                row().w(130.0).child(
                    text(option.label.clone())
                        .font(kit.ty.ui)
                        .color(c.text_base)
                        .truncate()
                        .min_w(0.0),
                ),
            )
            .child(track);
        let described = option
            .why_not_allowed
            .as_ref()
            .or(option.description.as_ref());
        if let Some(description) = described {
            option_row = option_row.description(description.clone());
        }
        if editable {
            option_row = option_row
                .focusable(true)
                .focus_ring(2.0, 2.0, c.border_focus)
                .on_focus_change(move |window: &mut Window, focused: bool, _| {
                    if focused {
                        window.pickers.model_focus = ModelPickerFocus::Option(index);
                    } else if window.pickers.model_focus == ModelPickerFocus::Option(index) {
                        window.pickers.model_focus = ModelPickerFocus::Other;
                    }
                });
        }
        section = section.child(option_row);
        if let Some(why) = &option.why_not_allowed {
            section = section.child(row().w_full().pl(142.0).child(crate::restricted::note(
                format!("model-picker-option-{index}-why"),
                why.clone(),
                kit,
            )));
        }
    }

    section
}

fn posture_section_view(
    section: &PostureSection,
    in_open_session: bool,
    target_unreachable: bool,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let editable = !target_unreachable;
    let mut container = col()
        .key("model-picker-posture")
        .w_full()
        .gap(1.0)
        .min_w(0.0)
        .child(
            row()
                .w_full()
                .pb(4.0)
                .gap(8.0)
                .center_y()
                .child(
                    text("Approval posture")
                        .font(kit.ty.small_medium)
                        .color(c.text_muted),
                )
                .child(
                    text(if in_open_session {
                        "for this session"
                    } else {
                        "for the session this begins"
                    })
                    .key("model-picker-posture-scope")
                    .font(kit.ty.small)
                    .color(c.text_faint),
                ),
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
            row().w_full().pt(6.0).px(8.0).child(
                text(notice)
                    .key("model-picker-posture-unknown-notice")
                    .font(kit.ty.small)
                    .color(c.warning.fg)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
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
        .gap(1.0)
        .radius(kit.radius.sm)
        .min_w(0.0);

    if show_label {
        group_col = group_col.child(
            row()
                .w_full()
                .px(8.0)
                .pt(if group_index == 0 { 0.0 } else { 8.0 })
                .pb(2.0)
                .gap(8.0)
                .child(text(group.label).font(kit.ty.small).color(c.text_faint)),
        );
    }

    for (row_index, choice) in group.rows.iter().enumerate() {
        let row_key = format!("model-picker-posture-row-{group_index}-{row_index}");
        let on = choice.overridden || choice.from_setting;
        let why_not = choice.why_not_allowed.as_deref();
        let editable = editable && why_not.is_none();
        let tick_ink = if editable { c.icon_base } else { c.text_faint };
        let mark = row().w(16.0).justify_center().child(if on {
            icon(kit.glyph.check_small, 12.0)
                .key(format!("{row_key}-tick"))
                .color(tick_ink)
        } else {
            el()
        });
        let mut choice_el = row()
            .key(row_key.clone())
            .role("radio")
            .label(format!("{}, {}", choice.words, choice.native))
            .description(why_not.unwrap_or(choice.meaning).to_owned())
            .checked(on)
            .w_full()
            .h(28.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.sm)
            .min_w(0.0)
            .child(mark)
            .child(
                row().w(140.0).child(
                    text(choice.words)
                        .key(format!("{row_key}-words"))
                        .font(kit.ty.ui)
                        .color(if editable { c.text_base } else { c.text_faint })
                        .truncate()
                        .min_w(0.0),
                ),
            )
            .child(
                row().grow(1.0).min_w(0.0).child(
                    text(why_not.unwrap_or(choice.meaning).to_owned())
                        .key(format!("{row_key}-meaning"))
                        .font(kit.ty.small)
                        .color(if editable { c.text_muted } else { c.text_faint })
                        .truncate()
                        .min_w(0.0),
                ),
            )
            .child(
                text(choice.native)
                    .key(format!("{row_key}-native"))
                    .font(kit.ty.mono)
                    .color(c.text_faint),
            );
        if choice.overridden {
            // A fill marks an override, while a value the Setting gives is only ticked.
            choice_el = choice_el.fill(c.layer_03);
        }
        if editable {
            let value = choice.value.clone();
            choice_el = kit
                .interactive(choice_el)
                .cursor(Cursor::Pointer)
                .preserve_focus_on_press(true)
                .on_press(move |window: &mut Window| {
                    window
                        .model
                        .model_picker_mut()
                        .choose_posture_override(value.clone());
                });
        } else {
            choice_el = choice_el.aria_disabled(true);
        }
        group_col = group_col.child(choice_el);
    }

    if let Some(follow) = &group.follow_setting {
        let why_not = follow.why_not_allowed.as_deref();
        let editable = editable && why_not.is_none();
        let tick_ink = if editable { c.icon_base } else { c.text_faint };
        let mark = row().w(16.0).justify_center().child(if follow.active {
            icon(kit.glyph.check_small, 12.0)
                .key("model-picker-posture-follow-tick")
                .color(tick_ink)
        } else {
            el()
        });
        let mut follow_el = row()
            .key("model-picker-posture-follow")
            .role("radio")
            .label(follow.label.clone())
            .checked(follow.active)
            .w_full()
            .h(28.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.sm)
            .min_w(0.0)
            .child(mark)
            .child(
                text(follow.label.clone())
                    .key("model-picker-posture-follow-label")
                    .font(kit.ty.ui)
                    .color(if editable { c.text_base } else { c.text_faint }),
            )
            .child(el().grow(1.0));
        if let Some(why) = why_not {
            follow_el = follow_el.description(why.to_owned()).child(
                text(why.to_owned())
                    .key("model-picker-posture-follow-why")
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .truncate()
                    .min_w(0.0),
            );
        } else if let Some(words) = &follow.setting_words {
            follow_el = follow_el.child(
                text(words.clone())
                    .key("model-picker-posture-follow-words")
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .truncate()
                    .min_w(0.0),
            );
        }
        if follow.active {
            follow_el = follow_el.fill(c.layer_03);
        }
        if editable {
            follow_el = kit
                .interactive(follow_el)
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
        group_col = group_col
            .child(
                row()
                    .w_full()
                    .py(3.0)
                    .child(el().w_full().h(1.0).fill(c.border_muted).a11y_hidden()),
            )
            .child(follow_el);
    }

    if editable {
        group_col = group_col
            .focusable(true)
            .focus_ring(2.0, 2.0, c.border_focus)
            .on_focus_change(move |window: &mut Window, focused: bool, _| {
                if focused {
                    window.pickers.model_focus = ModelPickerFocus::Posture(group_index);
                } else if window.pickers.model_focus == ModelPickerFocus::Posture(group_index) {
                    window.pickers.model_focus = ModelPickerFocus::Other;
                }
            });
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
/// - Return or `⌘⏎` / `Ctrl+Enter` anywhere is `"Use"` (except bare Return on a
///   Retry row from search, which asks the Provider again).
/// - From the search field: list keys (`↑`/`↓`, `⌃N`/`⌃P` on Mac) and
///   `PageUp`/`PageDown` move through the Models.
/// - From a Model Option row or posture group (reached by `Tab`): arrows step
///   the value.
fn model_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key == Key::Escape {
        if !tx.key_repeat() {
            window.close_model_picker(tx);
        }
        return true;
    }
    let focus = if window.pickers.model_search.focused {
        ModelPickerFocus::Search
    } else {
        window.pickers.model_focus
    };
    let bare_enter = bare(ev.mods) && ev.key == Key::Enter;
    let primary_enter = matches_chord(
        window.platform,
        ev,
        Chord::new(ModelKey::Enter, Modifiers::PRIMARY),
    );
    if bare_enter || primary_enter {
        if !tx.key_repeat() {
            if bare_enter
                && focus == ModelPickerFocus::Search
                && window.model.model_picker().is_retry_selected()
            {
                window.retry_model_catalog();
            } else if window.model.model_picker().can_apply() {
                window.apply_model_picker(tx);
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
        if self.refuse_view_if_unreachable() {
            return;
        }
        if self.model.open().route().is_none() && self.model.provisional().is_some() {
            return;
        }
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.pickers.workspace_menu = None;
        self.settings.clear_agent_picker_target();
        self.model.workspace_picker_mut().close();
        self.model.worktree_picker_mut().close();
        self.model.directory_browser_mut().close();
        self.model.close_subagent_picker();

        let current = self.model.agent_selection().cloned();
        let open_snapshot = self.model.open().snapshot();
        let in_open_session = open_snapshot.is_some();
        let request = if in_open_session {
            let provider_scope = current.as_ref().map(|selection| selection.provider.clone());
            let session_posture =
                open_snapshot.and_then(|snap| snap.session.approval_posture.clone());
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

    /// Opens the shared Model Picker stacked above Settings in Setting mode for
    /// an `AgentSelection` Open Setting (such as `derivation.errand`), always
    /// browsing and refreshing `Origin::Local` without altering an active
    /// Remote Outlook.
    pub(crate) fn open_setting_model_picker(&mut self, current: Option<&AgentSelection>) {
        self.leave_aside();
        self.sidebar.search.focused = false;
        self.pickers.workspace_menu = None;
        self.model.workspace_picker_mut().close();
        self.model.worktree_picker_mut().close();
        self.model.directory_browser_mut().close();
        self.settings.clear_list_browser_target();
        self.model.close_subagent_picker();

        let request = self.model.model_picker_mut().open_setting(current);
        self.composer.focused = false;
        self.pickers.model_search = TextEdit::new("");
        self.pickers.model_search.focused = true;
        self.pickers.model_focus = ModelPickerFocus::Search;
        self.reply(vec![Ask::Runtime(RuntimeRequest::ListModels(request))]);
    }

    /// Shuts the Model Picker with nothing applied and returns focus to either
    /// the originating `AgentSelection` Setting row (in Setting mode) or the
    /// composer.
    pub(crate) fn close_model_picker(&mut self, tx: &mut Tx) {
        if self.model.model_picker().purpose() == ModelPickerPurpose::Setting {
            self.pickers.model_search.focused = false;
            self.pickers.model_focus = ModelPickerFocus::Search;
            self.model.model_picker_mut().close();
            self.settings_cancel_agent_selection(tx);
            return;
        }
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
    pub(crate) fn apply_model_picker(&mut self, tx: &mut Tx) {
        if self.refuse_dialog_act_if_unreachable() {
            return;
        }
        let for_setting = self.model.model_picker().purpose() == ModelPickerPurpose::Setting;
        let Some(applied) = self.model.model_picker_mut().apply() else {
            return;
        };
        self.pickers.model_search.focused = false;
        self.pickers.model_focus = ModelPickerFocus::Search;
        if for_setting {
            self.settings_apply_agent_selection(applied.selection, tx);
            return;
        }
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
            self.model
                .set_landing_approval_posture(landing_posture.into_override());
        }
        if !asks.is_empty() {
            self.reply(asks);
        }
    }

    /// Cycles the current Model's unique Reasoning Effort option (`⌘T` / `Ctrl+T`).
    pub(crate) fn cycle_reasoning_effort(&mut self) {
        if self.refuse_view_if_unreachable() {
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
        if self.refuse_view_if_unreachable() {
            return;
        }
        let Some((session, request)) = self.model.cycle_approval_posture() else {
            return;
        };
        let mut asks = Vec::new();
        self.send_posture_update(session, request, &mut asks);
        self.reply(asks);
    }

    /// Resends a failed Approval Posture update from `"Try again"` under the composer.
    pub(crate) fn retry_approval_posture(&mut self) {
        if self.refuse_view_if_unreachable() {
            return;
        }
        let Some((session, request)) = self.model.retry_posture_request() else {
            return;
        };
        let mut asks = Vec::new();
        self.send_posture_update(session, request, &mut asks);
        self.reply(asks);
    }

    pub(crate) fn send_posture_update(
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
