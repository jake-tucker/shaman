//! Filing an issue, the one thing of the browser's that stands over the window: where, and from which of its
//! repository's templates; then what it says. The steps, what each offers and why one may not go on are the model's.

use rune::{El, KeyEvent, ScrollSpec, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit, Spinner, TextArea, TextInput};
use shaman_client_model::issues::{
    CreateField, CreateSheet, CreateStep, CreateTarget, IssuesSheet, PickerKind, TemplateRow,
    TextField, plain,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::IssueLabel;

use super::{IssuesAct, does, parts, popovers};
use crate::chords::list_step;
use crate::theme::Styles;
use crate::window::Window;

pub(crate) const DIALOG_KEY: &str = "issue-create";
pub(crate) const SCRIM_KEY: &str = "issue-create-scrim";
pub(crate) const CLOSE_KEY: &str = "issue-create-close";
pub(crate) const TEMPLATES_KEY: &str = "issue-create-templates";
pub(crate) const TITLE_KEY: &str = "issue-create-title";
pub(crate) const BODY_KEY: &str = "issue-create-body";
pub(crate) const LABELS_KEY: &str = "issue-create-labels";
pub(crate) const ASSIGNEES_KEY: &str = "issue-create-assignees";
pub(crate) const LINK_KEY: &str = "issue-create-link";
pub(crate) const FILE_KEY: &str = "issue-create-file";
pub(crate) const BACK_KEY: &str = "issue-create-back";
pub(crate) const DISCARD_KEY: &str = "issue-create-discard";
pub(crate) const FAILURE_KEY: &str = "issue-create-failure";
/// What takes the keys as the dialog opens.
pub(crate) const FIRST_KEY: &str = DIALOG_KEY;

const WIDTH: f32 = 620.0;
const MARGIN: f32 = 24.0;
const HEIGHT: f32 = 620.0;

/// Element key of a repository offered, and of a template.
pub(crate) fn target_key(target: &CreateTarget) -> String {
    format!(
        "issue-create-target-{}-{}-{}",
        target.origin.remote_name().unwrap_or("local"),
        target.scope.host,
        target.scope.scope
    )
}
pub(crate) fn template_key(place: usize) -> String {
    format!("issue-create-template-{place}")
}

/// Pushes the dialog into `layer` where an issue is being filed.
pub(crate) fn view(window: &Window, styles: &Styles, layer: &mut Vec<El>) {
    if !window.issue_dialog_open() {
        return;
    }
    let Some(IssuesSheet::Create(sheet)) = window.browsed().sheet() else {
        return;
    };
    let kit = &styles.kit;
    let c = &kit.c;
    let height = HEIGHT.min((window.viewport[1] - 2.0 * MARGIN).max(240.0));
    // What a picker of the form's opens stands over the dialog.
    let mut over = Vec::new();
    let (title, body, foot) = match sheet.step {
        CreateStep::Template => ("New issue", templates(window, sheet, kit), None),
        CreateStep::Form => (
            "New issue",
            form(window, sheet, kit, &mut over),
            Some(foot(window, sheet, kit)),
        ),
    };
    let place = sheet
        .target
        .as_ref()
        .filter(|_| sheet.step == CreateStep::Form)
        .map(|target| parts::quiet(format!("in {}", plain::one_line(&target.scope.scope)), kit));
    let mut panel = col()
        .key(DIALOG_KEY)
        .role("dialog")
        .label(title)
        .focusable(true)
        .w_full()
        .max_w(WIDTH)
        .max_h(height)
        .min_w(0.0)
        .min_h(0.0)
        .radius(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(
            row()
                .w_full()
                .px(16.0)
                .py(12.0)
                .gap(8.0)
                .center_y()
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                .child(
                    text(title)
                        .role("heading")
                        .level(1)
                        .font(kit.ty.body_medium)
                        .color(c.text_base),
                )
                .child(
                    row()
                        .grow(1.0)
                        .min_w(0.0)
                        .children(place.map(|place| place.truncate().min_w(0.0))),
                )
                .child(parts::icon_act(
                    kit.glyph.close,
                    "Close",
                    CLOSE_KEY,
                    IssuesAct::CloseCreate,
                    kit,
                )),
        )
        .child(
            col()
                .key("issue-create-scroll")
                .w_full()
                .shrink()
                .min_h(0.0)
                .scroll(ScrollSpec::default())
                .child(body),
        );
    panel = panel.children(foot);
    let panel = kit.elevate(panel, &kit.elevation.overlay).modal_tx(
        false,
        |window: &mut Window, tx: &mut Tx| {
            window.run_issues(IssuesAct::SheetBack, tx);
        },
    );
    layer.push(
        el().key(SCRIM_KEY)
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(c.scrim)
            .a11y_hidden(),
    );
    layer.push(
        col()
            .key("issue-create-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .padding(MARGIN)
            .center()
            .child(panel),
    );
    layer.extend(over);
}

fn heading(words: &'static str, kit: &Kit) -> El {
    text(words)
        .role("heading")
        .level(2)
        .font(kit.ty.small_medium)
        .color(kit.c.text_muted)
}

/// The first step: every repository an issue may be filed in, a fork that takes none told apart, and what the one
/// chosen offers to begin from.
fn templates(window: &Window, sheet: &CreateSheet, kit: &Kit) -> El {
    let browser = window.browsed();
    let targets = browser.create_targets();
    let mut body = col().w_full().padding(16.0).gap(8.0);
    if targets.is_empty() {
        return body.child(
            parts::said(
                StatusRole::Info,
                "None of your workspaces has a repository an issue can be filed in here",
                kit,
            )
            .key("issue-create-nowhere"),
        );
    }
    body = body.child(heading("Repository", kit));
    let mut places = col()
        .role("radiogroup")
        .label("Repository")
        .w_full()
        .gap(1.0);
    for target in targets {
        // The one stood in knows best whether it takes issues, its templates having said.
        let stood = sheet
            .target
            .as_ref()
            .filter(|stood| stood.origin == target.origin && stood.scope == target.scope);
        let enabled = stood.map_or(target.enabled, |stood| stood.enabled);
        let name = plain::one_line(&target.scope.scope);
        let mut about = vec![plain::one_line(&target.workspace)];
        if let Some(remote) = target.origin.remote_name() {
            about.push(format!("on {}", plain::one_line(remote)));
        }
        if !enabled {
            about.push("this fork doesn't take issues".to_owned());
        }
        about.retain(|words| !words.is_empty());
        let about = about.join(" · ");
        let line = row()
            .key(target_key(&target))
            .w_full()
            .min_w(0.0)
            .h(30.0)
            .px(8.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .child(
                icon(kit.glyph.check_small, 13.0)
                    .color(kit.c.icon_base)
                    .opacity(if stood.is_some() { 1.0 } else { 0.0 })
                    .a11y_hidden(),
            )
            .child(
                text(name.clone())
                    .font(kit.ty.ui)
                    .color(if enabled || stood.is_some() {
                        kit.c.text_base
                    } else {
                        kit.c.text_muted
                    })
                    .truncate()
                    .min_w(0.0),
            )
            .child(
                text(about.clone())
                    .font(kit.ty.small)
                    // On the fill that marks the one chosen, quieter words would not read.
                    .color(if stood.is_some() {
                        kit.c.text_base
                    } else {
                        kit.c.text_muted
                    })
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        let line = if stood.is_some() {
            line.fill(kit.c.layer_03)
        } else if enabled {
            kit.interactive(line)
        } else {
            line
        };
        let line = line
            .role("radio")
            .label(name)
            .description(about)
            .checked(stood.is_some());
        places = places.child(if enabled {
            line.focusable(true)
                .on_press(does(IssuesAct::ChooseTarget(target)))
        } else {
            line.disabled(true)
        });
    }
    body = body.child(places).child(heading("Start from", kit).mt(6.0));
    if sheet.is_reading() {
        body = body.child(
            row()
                .role("status")
                .gap(8.0)
                .padding(8.0)
                .center_y()
                .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
                .child(parts::quiet("Reading its templates…", kit)),
        );
    }
    let mut offered = col()
        .key(TEMPLATES_KEY)
        .role("group")
        .label("Start from")
        .focus_group()
        .w_full()
        .gap(6.0)
        .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            let Some(step) = list_step(window.platform, ev) else {
                return false;
            };
            window.run_issues(IssuesAct::SheetStep(step), tx);
            true
        });
    for (place, offer) in browser.template_rows().into_iter().enumerate() {
        let external = matches!(offer, TemplateRow::External(_));
        let name = offer.name();
        let about = match &offer {
            TemplateRow::Blank => "Begin with nothing written".to_owned(),
            offer => offer.about(),
        };
        let line = kit.interactive(
            row()
                .key(template_key(place))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(9.0)
                .gap(10.0)
                .center_y()
                .radius(kit.radius.md)
                .border(1.0, kit.c.border_base)
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(1.0)
                        .child(
                            text(name.clone())
                                .font(kit.ty.ui_medium)
                                .color(kit.c.text_base)
                                .truncate()
                                .min_w(0.0),
                        )
                        .children(
                            (!about.is_empty())
                                .then(|| parts::quiet(about.clone(), kit).wrap().min_w(0.0)),
                        ),
                )
                .children(
                    external.then(|| icon(&parts::EXTERNAL_ICON, 14.0).color(kit.c.icon_muted)),
                ),
        );
        offered = offered.child(
            line.role(if external { "link" } else { "button" })
                .focusable(true)
                .label(if external {
                    format!("{name}, opens in your browser")
                } else {
                    name
                })
                .description(about)
                .on_press(does(IssuesAct::SheetRow(place))),
        );
    }
    body = body.child(offered);
    if let Some(why) = &sheet.failure {
        body = body.child(parts::failure(why, FAILURE_KEY, kit));
    }
    body
}

/// The second step: what the issue says, its labels and whom it is for, and whether the Session open behind links it.
fn form(window: &Window, sheet: &CreateSheet, kit: &Kit, over: &mut Vec<El>) -> El {
    let filing = sheet.is_filing();
    let fields = &window.issues.fields;
    let set = |kind: PickerKind, words: &'static str, held: Vec<El>, over: &mut Vec<El>| {
        let field = match kind {
            PickerKind::Labels => CreateField::Labels,
            PickerKind::Assignees => CreateField::Assignees,
        };
        let trigger = Button::new("Change")
            .variant(ButtonVariant::Outline)
            .control_size(ControlSize::Small)
            .disabled(filing)
            .on_press(does(IssuesAct::CreateField(field)))
            .build(kit)
            .key(popovers::draft_trigger_key(kind))
            .label(words);
        let mut line = row()
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .wrap()
            .center_y()
            .child(popovers::draft_choices(window, kind, trigger, kit, over));
        if held.is_empty() {
            line = line.child(parts::quiet("None", kit));
        }
        line.children(held)
    };
    let labels = sheet
        .labels
        .iter()
        .map(|name| {
            parts::label_pill(
                &IssueLabel {
                    name: name.clone(),
                    color: None,
                    description: None,
                },
                kit,
            )
            .max_w(220.0)
        })
        .collect();
    let assignees = sheet
        .assignees
        .iter()
        .map(|login| parts::pill(None, format!("@{}", plain::one_line(login)), kit).max_w(220.0))
        .collect();
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .padding(16.0)
        .gap(8.0)
        .child(heading("Title", kit).a11y_hidden())
        .child(
            TextInput::new(&fields.create_title)
                .label("Title")
                .placeholder("What is wrong, or wanted")
                .width(None)
                .read_only(filing)
                .on_edit(|window: &mut Window| &mut window.issues.fields.create_title)
                .on_change(|window: &mut Window, _| {
                    window.issue_field_edited(TextField::CreateTitle);
                })
                .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| files(window, ev, tx))
                .build(kit)
                .key(TITLE_KEY),
        )
        .child(heading("Description", kit).a11y_hidden().mt(4.0))
        .child(
            TextArea::new(&fields.create_body)
                .label("Description")
                .placeholder("Description (Markdown)")
                .width(None)
                .auto_grow(8, 16)
                .return_inserts_newline(true)
                .read_only(filing)
                .on_edit(|window: &mut Window| &mut window.issues.fields.create_body)
                .on_change(|window: &mut Window, _| {
                    window.issue_field_edited(TextField::CreateBody);
                })
                .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| files(window, ev, tx))
                .build(kit)
                .key(BODY_KEY),
        )
        .child(heading("Labels", kit).mt(4.0))
        .child(set(PickerKind::Labels, "Change labels", labels, over))
        .child(heading("Assignees", kit).mt(4.0))
        .child(set(
            PickerKind::Assignees,
            "Change assignees",
            assignees,
            over,
        ));
    if let Some(active) = sheet.linkable() {
        let title = plain::one_line(&active.title);
        body = body.child(
            Checkbox::new(sheet.link)
                .label(if title.is_empty() {
                    "Link it to the session you have open".to_owned()
                } else {
                    format!("Link it to the session you have open, “{title}”")
                })
                .on_toggle_tx(does(IssuesAct::CreateField(CreateField::Link)))
                .build(kit)
                .key(LINK_KEY)
                .mt(6.0),
        );
    }
    body
}

/// Files the issue where `ev` is the chord that sends.
fn files(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let sends = popovers::sends(window, ev);
    if sends {
        window.run_issues(IssuesAct::SheetSubmit, tx);
    }
    sends
}

/// The form's foot, always in view: why it was not filed, and what files it, steps back, or lets go of it.
fn foot(_window: &Window, sheet: &CreateSheet, kit: &Kit) -> El {
    let foot = col()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(10.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted);
    let acts = row().w_full().gap(6.0).child(row().grow(1.0));
    if sheet.is_discarding() {
        return foot
            .child(
                parts::said(
                    StatusRole::Warning,
                    "What you typed isn't saved. Discard it?",
                    kit,
                )
                .key(FAILURE_KEY),
            )
            .child(
                acts.child(parts::act(
                    "Keep editing",
                    ButtonVariant::Ghost,
                    "issue-create-keep",
                    IssuesAct::KeepFiling,
                    kit,
                ))
                .child(parts::act(
                    "Discard",
                    ButtonVariant::Outline,
                    DISCARD_KEY,
                    IssuesAct::SheetBack,
                    kit,
                )),
            );
    }
    foot.children(
        sheet
            .failure
            .as_ref()
            .map(|why| parts::failure(why, FAILURE_KEY, kit)),
    )
    .child(
        acts.child(parts::act(
            if sheet.is_filing() { "Close" } else { "Back" },
            ButtonVariant::Ghost,
            BACK_KEY,
            IssuesAct::SheetBack,
            kit,
        ))
        .child(
            Button::new(if sheet.is_filing() {
                "Filing…"
            } else {
                "File issue"
            })
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .disabled(sheet.is_filing())
            .on_press(does(IssuesAct::SheetSubmit))
            .build(kit)
            .key(FILE_KEY),
        ),
    )
}
