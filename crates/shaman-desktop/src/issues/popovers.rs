//! The browser's pickers, each a popover by what opens it: the views, a state, the labels or assignees, the reactions,
//! and the Sessions an issue may be linked to. Each draws one of the model's sheets, whose rows, choice and failure
//! are the model's.

use rune::{El, Key, KeyEvent, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Placement, Popover, Spinner, TextInput};
use shaman_client_model::chord::{Chord, Modifiers};
use shaman_client_model::issues::{
    ChoicesSheet, InspectorItem, IssuesBrowser, IssuesFocus, IssuesOutcome, IssuesSheet,
    PickerKind, TextField, ViewId, plain, reaction_glyph,
};

use super::{IssuesAct, create, does, inbox, inspector, parts, reader};
use crate::chords::list_step;
use crate::composer::bare;
use crate::window::Window;

pub(crate) const POPOVER_KEY: &str = "issues-popover";
pub(crate) const ROWS_KEY: &str = "issues-popover-rows";
pub(crate) const QUERY_KEY: &str = "issues-popover-query";
pub(crate) const FAILURE_KEY: &str = "issues-popover-failure";
pub(crate) const SAVE_KEY: &str = "issues-popover-save";
pub(crate) const CANCEL_KEY: &str = "issues-popover-cancel";
pub(crate) const NEW_VIEW_KEY: &str = "issues-view-new";
pub(crate) const REFILTER_KEY: &str = "issues-view-refilter";
pub(crate) const VIEW_NAME_KEY: &str = "issues-view-name";
pub(crate) const VIEW_SAVE_KEY: &str = "issues-view-save";
pub(crate) const VIEW_REMOVE_KEY: &str = "issues-view-remove-confirm";

const WIDTH: f32 = 280.0;
/// How tall a picker's rows grow before they scroll.
const ROWS_HEIGHT: f32 = 280.0;

/// Element key of the open picker's row at `place`.
pub(crate) fn row_key(place: usize) -> String {
    format!("issues-popover-row-{place}")
}

pub(crate) fn rename_key(place: usize) -> String {
    format!("issues-view-rename-{place}")
}

pub(crate) fn remove_key(place: usize) -> String {
    format!("issues-view-remove-{place}")
}

/// Whether `sheet` is drawn as a popover.
pub(crate) fn is_one(sheet: &IssuesSheet) -> bool {
    part_of(sheet).is_some()
}

/// Which part what opened `sheet` stands in, where it is drawn as a popover.
pub(crate) fn part_of(sheet: &IssuesSheet) -> Option<IssuesFocus> {
    match sheet {
        IssuesSheet::Views(_) => Some(IssuesFocus::Inbox),
        IssuesSheet::State(_) | IssuesSheet::Choices(_) | IssuesSheet::Link(_) => {
            Some(IssuesFocus::Inspector)
        }
        IssuesSheet::Reactions(_) => Some(IssuesFocus::Reader),
        IssuesSheet::Filters(_)
        | IssuesSheet::Comment(_)
        | IssuesSheet::Edit(_)
        | IssuesSheet::Create(_) => None,
    }
}

/// What the keys go back to once `sheet` closes, where they left it.
pub(crate) fn opened_by(sheet: &IssuesSheet) -> Option<String> {
    Some(match sheet {
        IssuesSheet::Views(_) => inbox::VIEWS_KEY.to_owned(),
        IssuesSheet::State(_) => inspector::item_key(&InspectorItem::State),
        IssuesSheet::Choices(sheet) => inspector::item_key(&match sheet.kind {
            PickerKind::Labels => InspectorItem::Labels,
            PickerKind::Assignees => InspectorItem::Assignees,
        }),
        IssuesSheet::Link(_) => inspector::item_key(&InspectorItem::Link),
        IssuesSheet::Reactions(sheet) => reader::react_key(sheet.comment.as_deref()),
        IssuesSheet::Create(_) => inbox::NEW_KEY.to_owned(),
        IssuesSheet::Comment(_) | IssuesSheet::Edit(_) | IssuesSheet::Filters(_) => return None,
    })
}

/// Carries out the row focus stands on as pressing it does: a choice is turned over, and anything else done.
pub(crate) fn carry_out(browser: &mut IssuesBrowser) -> IssuesOutcome {
    if browser.choices().is_some() || matches!(browser.sheet(), Some(IssuesSheet::Link(_))) {
        browser.sheet_toggle();
        return IssuesOutcome::Nothing;
    }
    browser.sheet_activate()
}

fn focused(browser: &IssuesBrowser) -> Option<usize> {
    if let Some(choices) = browser.choices() {
        return choices.rows().iter().position(|row| row.focused);
    }
    match browser.sheet()? {
        IssuesSheet::Views(_) => browser.view_rows().iter().position(|row| row.focused),
        IssuesSheet::Link(_) => browser.link_rows().iter().position(|row| row.focused),
        IssuesSheet::State(sheet) => Some(sheet.cursor),
        IssuesSheet::Reactions(sheet) => Some(sheet.cursor),
        _ => None,
    }
}

/// Element key of the row focus stands on.
pub(crate) fn focused_row(browser: &IssuesBrowser) -> Option<String> {
    focused(browser).map(row_key)
}

/// What takes the keys as a picker opens: the field narrowing its rows, or the row focused.
pub(crate) fn first_focus(browser: &IssuesBrowser) -> Option<String> {
    if browser.choices().is_some() || matches!(browser.sheet(), Some(IssuesSheet::Link(_))) {
        return Some(QUERY_KEY.to_owned());
    }
    focused_row(browser)
}

/// A picker by `trigger`, holding `body` where `open`. `by` names the trigger apart from every other drawn, since it is
/// how the picker finds what it stands beside.
fn popover(
    by: &str,
    trigger: El,
    open: bool,
    label: &str,
    body: Vec<El>,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let popover = Popover::new(format!("issues-popover-{by}"))
        .trigger(trigger)
        .open(open)
        .label(label.to_owned())
        .placement(Placement::BottomStart)
        .width(WIDTH)
        .padding(6.0)
        .on_close_tx(does(IssuesAct::SheetBack))
        .child(
            col()
                .key(POPOVER_KEY)
                .w_full()
                .min_w(0.0)
                .min_h(0.0)
                .shrink()
                .children(body),
        );
    if open {
        popover.build(kit, layer)
    } else {
        popover.build_trigger(kit)
    }
}

/// The rows of a picker, moved through by the list's keys.
fn rows(label: &str, role: &'static str, rows: Vec<El>) -> El {
    let mut list = col()
        .role(role)
        .label(label.to_owned())
        .focus_group()
        .w_full()
        .gap(1.0)
        .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            if let Some(step) = list_step(window.platform, ev) {
                window.run_issues(IssuesAct::SheetStep(step), tx);
                return true;
            }
            let chosen = ev.key == Key::Enter && bare(ev.mods);
            if chosen {
                window.run_issues(IssuesAct::SheetActivate, tx);
            }
            chosen
        });
    for row in rows {
        list = list.child(row);
    }
    col()
        .key(ROWS_KEY)
        .w_full()
        .max_h(ROWS_HEIGHT)
        .min_h(0.0)
        .shrink()
        .scroll(ScrollSpec::default())
        .child(list)
}

/// One row: `lead`, its words and what more is said of them, marked where `focused`.
struct Row {
    place: usize,
    role: &'static str,
    chosen: bool,
    focused: bool,
    lead: Option<El>,
    words: String,
    about: Option<String>,
}

impl Row {
    fn draw(self, kit: &Kit) -> El {
        let mut words = col().grow(1.0).min_w(0.0).child(
            text(self.words.clone())
                .font(kit.ty.ui)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        );
        if let Some(about) = &self.about {
            words = words.child(
                text(about.clone())
                    .font(kit.ty.small)
                    // On the fill that marks focus, quieter words would not read.
                    .color(if self.focused {
                        kit.c.text_base
                    } else {
                        kit.c.text_muted
                    })
                    .truncate()
                    .min_w(0.0),
            );
        }
        let row = row()
            .key(row_key(self.place))
            .w_full()
            .min_w(0.0)
            .px(8.0)
            .py(5.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .child(
                icon(kit.glyph.check_small, 13.0)
                    .color(kit.c.icon_base)
                    .opacity(if self.chosen { 1.0 } else { 0.0 })
                    .a11y_hidden(),
            )
            .children(self.lead)
            .child(words);
        let row = if self.focused {
            row.fill(kit.c.layer_03)
        } else {
            kit.interactive(row)
        };
        let row = row
            .role(self.role)
            .label(self.words)
            .focusable(true)
            .on_press(does(IssuesAct::SheetRow(self.place)));
        let row = match self.role {
            "checkbox" | "radio" => row.checked(self.chosen),
            _ => row.focus_selected(self.focused),
        };
        match self.about {
            Some(about) => row.description(about),
            None => row,
        }
    }
}

fn query(window: &Window, label: &'static str, field: TextField, kit: &Kit) -> El {
    TextInput::new(&window.issues.fields.query)
        .label(label)
        .placeholder(label)
        .width(None)
        .leading_icon(kit.glyph.search)
        .active_descendant(focused_row(window.browsed()))
        .on_edit(|window: &mut Window| &mut window.issues.fields.query)
        .on_change(move |window: &mut Window, _| window.issue_field_edited(field))
        .on_key(query_key)
        .build(kit)
        .key(QUERY_KEY)
        .mb(6.0)
}

/// A picker's field: the list's keys move through what it narrows, Return turns the row over, and ⌘Return (Ctrl+Return
/// off a Mac) saves.
fn query_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.run_issues(IssuesAct::SheetStep(step), tx);
        return true;
    }
    if stepped_back(window, ev, tx) {
        return true;
    }
    if sends(window, ev) {
        window.run_issues(IssuesAct::SheetSubmit, tx);
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        window.run_issues(IssuesAct::SheetActivate, tx);
        return true;
    }
    false
}

/// Steps back out of the picker on Esc, which its field would otherwise take to give up the keys alone.
fn stepped_back(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let steps = ev.key == Key::Escape && bare(ev.mods);
    if steps {
        window.run_issues(IssuesAct::SheetBack, tx);
    }
    steps
}

/// Whether `ev` is the chord sending what is written: ⌘Return on a Mac, Ctrl+Return elsewhere.
pub(crate) fn sends(window: &Window, ev: &KeyEvent) -> bool {
    crate::chords::matches(
        window.platform,
        ev,
        Chord::new(shaman_client_model::chord::Key::Enter, Modifiers::PRIMARY),
    )
}

fn failed(words: Option<&str>, kit: &Kit) -> Option<El> {
    words.map(|words| parts::failure(words, FAILURE_KEY, kit).px(8.0).py(6.0))
}

fn busy(words: &'static str, kit: &Kit) -> El {
    row()
        .key("issues-popover-busy")
        .role("status")
        .gap(8.0)
        .px(8.0)
        .py(6.0)
        .center_y()
        .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
        .child(parts::quiet(words, kit))
}

pub(crate) fn views_open(window: &Window) -> bool {
    matches!(window.browsed().sheet(), Some(IssuesSheet::Views(_)))
}

/// The views by `trigger`: each turned to by pressing it, a saved one renamed or removed; then what keeps the filters
/// now shown.
pub(crate) fn views(window: &Window, trigger: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let browser = window.browsed();
    let Some(IssuesSheet::Views(sheet)) = browser.sheet() else {
        return popover("views", trigger, false, "Views", Vec::new(), kit, layer);
    };
    let changing = browser.is_changing_views();
    let mut list = Vec::new();
    let mut removing = None;
    for (place, offered) in browser.view_rows().into_iter().enumerate() {
        let saved = matches!(offered.view.id, ViewId::Saved(_));
        let name = offered.view.name.clone();
        if offered.confirming.is_some() {
            removing = Some((place, name.clone()));
        }
        let item = Row {
            place,
            role: "option",
            chosen: offered.view.active,
            focused: offered.focused,
            lead: None,
            words: name.clone(),
            about: None,
        }
        .draw(kit)
        .on_press(does(IssuesAct::View(offered.view.id)))
        .grow(1.0);
        let mut line = row().w_full().min_w(0.0).gap(2.0).center_y().child(item);
        if saved {
            line = line
                .child(
                    parts::icon_act(
                        &parts::EDIT_ICON,
                        "Rename view",
                        rename_key(place),
                        IssuesAct::RenameView(place),
                        kit,
                    )
                    .label(format!("Rename {name}")),
                )
                .child(
                    parts::icon_act(
                        &parts::REMOVE_ICON,
                        "Remove view",
                        remove_key(place),
                        IssuesAct::RemoveView(place),
                        kit,
                    )
                    .label(format!("Remove {name}")),
                );
        }
        list.push(line);
    }
    let mut body = vec![rows("Views", "listbox", list)];
    if let Some(problem) = browser.views_problem() {
        body.push(
            parts::failure(problem, "issues-views-problem", kit)
                .px(8.0)
                .py(6.0),
        );
    }
    let foot = col()
        .w_full()
        .gap(6.0)
        .mt(6.0)
        .pt(8.0)
        .px(2.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted);
    let foot = if let Some((place, name)) = removing {
        foot.child(
            text(format!("Remove {name}?"))
                .font(kit.ty.ui)
                .color(kit.c.text_base)
                .wrap(),
        )
        .child(
            row()
                .gap(6.0)
                .child(parts::act(
                    "Remove",
                    ButtonVariant::Outline,
                    VIEW_REMOVE_KEY,
                    IssuesAct::RemoveView(place),
                    kit,
                ))
                .child(parts::act(
                    "Keep",
                    ButtonVariant::Ghost,
                    "issues-view-keep",
                    IssuesAct::KeepView,
                    kit,
                )),
        )
    } else if let Some(naming) = &sheet.naming {
        foot.child(
            TextInput::new(&window.issues.fields.view_name)
                .label("Name of the view")
                .placeholder("Name this view")
                .width(None)
                .read_only(naming.saving)
                .on_edit(|window: &mut Window| &mut window.issues.fields.view_name)
                .on_change(|window: &mut Window, _| window.issue_field_edited(TextField::ViewName))
                .on_submit(does(IssuesAct::SheetActivate))
                .on_key(stepped_back)
                .build(kit)
                .key(VIEW_NAME_KEY),
        )
        .child(
            row()
                .gap(6.0)
                .child(
                    Button::new(if naming.saving { "Saving…" } else { "Save" })
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .disabled(naming.saving)
                        .on_press(does(IssuesAct::SheetActivate))
                        .build(kit)
                        .key(VIEW_SAVE_KEY),
                )
                .child(parts::act(
                    "Cancel",
                    ButtonVariant::Ghost,
                    CANCEL_KEY,
                    IssuesAct::SheetBack,
                    kit,
                )),
        )
    } else {
        let mut foot = foot;
        if browser.may_refilter_view() {
            foot = foot.child(
                Button::new(format!("Update {}", browser.view_label().0))
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .disabled(changing)
                    .on_press(does(IssuesAct::RefilterView))
                    .build(kit)
                    .key(REFILTER_KEY),
            );
        }
        foot.child(
            Button::new("+ Save current view")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .disabled(changing)
                .on_press(does(IssuesAct::NameView))
                .build(kit)
                .key(NEW_VIEW_KEY),
        )
    };
    body.push(foot.children(failed(sheet.failure.as_deref(), kit)));
    popover("views", trigger, true, "Views", body, kit, layer)
}

/// The states the issue may be moved to, by `trigger`.
pub(crate) fn state(window: &Window, trigger: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let Some(IssuesSheet::State(sheet)) = window.browsed().sheet() else {
        return popover("state", trigger, false, "State", Vec::new(), kit, layer);
    };
    let list = sheet
        .states
        .iter()
        .enumerate()
        .map(|(place, state)| {
            Row {
                place,
                role: "radio",
                chosen: state.current,
                focused: place == sheet.cursor,
                lead: Some(parts::dot(7.0, parts::state_color(state.category, kit))),
                words: plain::one_line(&state.name),
                about: None,
            }
            .draw(kit)
        })
        .collect();
    let mut body = vec![rows("State", "radiogroup", list)];
    if sheet.is_saving() {
        body.push(busy("Changing the state…", kit));
    }
    body.extend(failed(sheet.failure.as_deref(), kit));
    popover("state", trigger, true, "State", body, kit, layer)
}

/// The labels or the assignees of the issue shown, by `trigger`.
pub(crate) fn choices(
    window: &Window,
    kind: PickerKind,
    trigger: El,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    match window.browsed().sheet() {
        Some(IssuesSheet::Choices(sheet)) if sheet.kind == kind => popover(
            kind.title(),
            trigger,
            true,
            kind.title(),
            choices_body(window, sheet, kit),
            kit,
            layer,
        ),
        _ => popover(
            kind.title(),
            trigger,
            false,
            kind.title(),
            Vec::new(),
            kit,
            layer,
        ),
    }
}

/// Those of the issue being filed, by `trigger` on its form.
pub(crate) fn draft_choices(
    window: &Window,
    kind: PickerKind,
    trigger: El,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    match window.browsed().choices() {
        Some(sheet) if sheet.kind == kind => popover(
            &format!("draft-{}", kind.title()),
            trigger,
            true,
            kind.title(),
            choices_body(window, sheet, kit),
            kit,
            layer,
        ),
        _ => popover(
            &format!("draft-{}", kind.title()),
            trigger,
            false,
            kind.title(),
            Vec::new(),
            kit,
            layer,
        ),
    }
}

fn choices_body(window: &Window, sheet: &ChoicesSheet, kit: &Kit) -> Vec<El> {
    let offered = sheet.rows();
    let none = offered.is_empty() && !sheet.is_reading();
    let list = offered
        .into_iter()
        .enumerate()
        .map(|(place, offered)| {
            Row {
                place,
                role: "checkbox",
                chosen: offered.chosen,
                focused: offered.focused,
                lead: (sheet.kind == PickerKind::Labels)
                    .then(|| parts::label_dot(offered.color.as_deref(), kit)),
                words: plain::one_line(&offered.name),
                about: offered.about,
            }
            .draw(kit)
        })
        .collect();
    let field = match sheet.kind {
        PickerKind::Labels => "Find labels",
        PickerKind::Assignees => "Find people",
    };
    let mut body = vec![
        query(window, field, TextField::ChoicesQuery, kit),
        rows(sheet.kind.title(), "group", list),
    ];
    if sheet.is_reading() {
        body.push(busy("Reading…", kit));
    } else if none {
        body.push(
            parts::quiet("Nothing matches", kit)
                .key("issues-popover-none")
                .padding(8.0),
        );
    }
    body.extend(failed(sheet.failure.as_deref(), kit));
    body.push(
        row()
            .key("issues-popover-foot")
            .w_full()
            .mt(6.0)
            .pt(8.0)
            .px(2.0)
            .gap(6.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
            .child(
                Button::new(if sheet.is_saving() {
                    "Saving…"
                } else {
                    "Save"
                })
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(sheet.is_saving())
                .on_press(does(IssuesAct::SheetSubmit))
                .build(kit)
                .key(SAVE_KEY),
            )
            .child(parts::act(
                "Cancel",
                ButtonVariant::Ghost,
                CANCEL_KEY,
                IssuesAct::SheetBack,
                kit,
            )),
    );
    body
}

/// The reactions that may be given to the issue, or to its comment `comment`, by `trigger`.
pub(crate) fn reactions(
    window: &Window,
    comment: Option<&str>,
    trigger: El,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let browser = window.browsed();
    let sheet = match browser.sheet() {
        Some(IssuesSheet::Reactions(sheet)) if sheet.comment.as_deref() == comment => sheet,
        _ => {
            return popover(
                &format!("react-{}", comment.unwrap_or("issue")),
                trigger,
                false,
                "Reactions",
                Vec::new(),
                kit,
                layer,
            );
        }
    };
    let list = browser
        .reaction_rows()
        .into_iter()
        .enumerate()
        .filter_map(|(place, (kind, given, focused))| {
            Some(
                Row {
                    place,
                    role: "checkbox",
                    chosen: given,
                    focused,
                    lead: Some(
                        text(reaction_glyph(kind)?)
                            .font(kit.ty.ui)
                            .color(kit.c.text_base)
                            .a11y_hidden(),
                    ),
                    words: reader::reaction_name(kind).to_owned(),
                    about: None,
                }
                .draw(kit),
            )
        })
        .collect();
    let mut body = vec![rows("Reactions", "group", list)];
    if sheet.is_saving() {
        body.push(busy("Changing the reaction…", kit));
    }
    body.extend(failed(sheet.failure.as_deref(), kit));
    popover(
        &format!("react-{}", comment.unwrap_or("issue")),
        trigger,
        true,
        "Reactions",
        body,
        kit,
        layer,
    )
}

/// The top-level Sessions the issue may be linked to, by `trigger`: pressing one links it or takes its link away.
pub(crate) fn link(window: &Window, trigger: El, kit: &Kit, layer: &mut Vec<El>) -> El {
    let browser = window.browsed();
    let Some(IssuesSheet::Link(sheet)) = browser.sheet() else {
        return popover(
            "link",
            trigger,
            false,
            "Link to session",
            Vec::new(),
            kit,
            layer,
        );
    };
    let offered = browser.link_rows();
    let none = offered.is_empty() && !browser.is_reading_sessions();
    let list = offered
        .into_iter()
        .enumerate()
        .map(|(place, offered)| {
            let mut about = offered
                .session
                .origin
                .remote_name()
                .map(|remote| format!("On {}", plain::one_line(remote)));
            if offered.changing {
                about = Some("Changing its link…".to_owned());
            }
            Row {
                place,
                role: "checkbox",
                chosen: offered.linked,
                focused: offered.focused,
                lead: None,
                words: if offered.title.is_empty() {
                    "Untitled session".to_owned()
                } else {
                    offered.title
                },
                about,
            }
            .draw(kit)
        })
        .collect();
    let mut body = vec![
        query(window, "Find sessions", TextField::LinkQuery, kit),
        rows("Sessions", "group", list),
    ];
    if browser.is_reading_sessions() {
        body.push(busy("Reading sessions…", kit));
    } else if none {
        body.push(
            parts::quiet("No sessions match", kit)
                .key("issues-popover-none")
                .padding(8.0),
        );
    }
    for problem in browser.session_problems() {
        body.push(
            parts::said(
                shaman_client_model::status::StatusRole::Warning,
                &problem,
                kit,
            )
            .px(8.0)
            .py(4.0),
        );
    }
    body.extend(failed(sheet.failure.as_deref(), kit));
    popover("link", trigger, true, "Link to session", body, kit, layer)
}

/// What opens the labels or assignees on the form of an issue being filed.
pub(crate) fn draft_trigger_key(kind: PickerKind) -> &'static str {
    match kind {
        PickerKind::Labels => create::LABELS_KEY,
        PickerKind::Assignees => create::ASSIGNEES_KEY,
    }
}
