//! What the open Session links, dropped beneath the band: each pull request with its checks, its review, whether it
//! merges and how it is watched, then each issue. Linking something more is a small dialog of its own.

use rune::{Align, El, ScrollSpec, Side, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner, TextInput};
use shaman_client_model::pull_request_work::{
    ChecksReading, IssueCard, LINKS_AND_WATCHES, LinkAct, LinkForm, LinkKey, LinkKind,
    NOTHING_LINKED, PullRequestCard, WorkField, WorkSheet, until_word,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{IssueRef, PullRequestRef, PullRequestWatchUntil};

use super::parts::{
    self, LINK_ICON, Sheet, act, checks_mark, choice, dot, icon_act, look_icon, watch_mark,
};
use super::{WorkAct, band, does};
use crate::issues::ISSUES_ICON;
use crate::issues::parts::{self as said, EXTERNAL_ICON};
use crate::theme::{self, PullRequestInks};
use crate::window::Window;

pub(crate) const POPOVER_KEY: &str = "links-popover";
pub(crate) const ADD_KEY: &str = "links-add";
pub(crate) const NOTICE_KEY: &str = "links-notice";
pub(crate) const NOTHING_KEY: &str = "links-nothing";
pub(crate) const REFERENCE_KEY: &str = "link-reference";
pub(crate) const LINK_KEY: &str = "link-submit";
pub(crate) const PROBLEM_KEY: &str = "link-problem";

const WIDTH: f32 = 460.0;
/// How tall the popover grows before what it lists scrolls.
const HEIGHT: f32 = 560.0;

/// What names a linked pull request's card, and everything on it.
pub(crate) fn card_key(named: &PullRequestRef) -> String {
    format!("links-{}/{}#{}", named.host, named.repository, named.number)
}

/// The key of what does `what` to a linked pull request.
pub(crate) fn pull_request_key(named: &PullRequestRef, what: &str) -> String {
    format!("{}-{what}", card_key(named))
}

/// The key of a linked issue's row, and of what does `what` to it.
pub(crate) fn issue_key(issue: &IssueRef, what: &str) -> String {
    format!(
        "links-issue-{}/{}/{}-{what}",
        issue.host, issue.scope, issue.key
    )
}

/// Draws the popover, or the dialog linking something more, into `layer`.
pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let Some(WorkSheet::Links(sheet)) = window.model.work().sheet() else {
        return;
    };
    match &sheet.form {
        Some(form) => link_form(window, form, kit, layer),
        None => popover(window, kit, layer),
    }
}

fn popover(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let work = window.model.work();
    let Some(links) = window.model.shown_links() else {
        return;
    };
    let c = &kit.c;
    let inks = PullRequestInks::of(kit);
    let head = row()
        .w_full()
        .pl(14.0)
        .pr(8.0)
        .py(7.0)
        .gap(6.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
        .child(
            text(LINKS_AND_WATCHES)
                .role("heading")
                .level(1)
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .grow(1.0),
        )
        .child(act(
            "+ Link…",
            ButtonVariant::Ghost,
            ADD_KEY,
            WorkAct::AddLink,
            kit,
        ));
    let mut list = col().w_full().min_w(0.0).padding(8.0).gap(8.0);
    if links.is_empty() {
        list = list.child(
            said::quiet(NOTHING_LINKED, kit)
                .key(NOTHING_KEY)
                .wrap()
                .padding(6.0),
        );
    }
    for card in work.pull_request_cards(&links) {
        list = list.child(pull_request(&card, &inks, kit));
    }
    let issues = work.issue_cards(&links);
    if !issues.is_empty() {
        let mut rows = col().w_full().min_w(0.0).gap(2.0);
        for card in issues {
            rows = rows.child(issue(&card, kit));
        }
        list = list.child(rows);
    }
    let mut panel = col()
        .key(POPOVER_KEY)
        .role("dialog")
        .label(LINKS_AND_WATCHES)
        .focusable(true)
        .autofocus()
        .w(WIDTH)
        .max_h(HEIGHT)
        .min_h(0.0)
        .radius(kit.radius.xl)
        .clip_rounded(kit.radius.xl)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(head);
    if let Some(notice) = work.notice() {
        panel = panel.child(
            row()
                .w_full()
                .px(14.0)
                .py(8.0)
                .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted)
                .child(parts::notice(notice, NOTICE_KEY, kit)),
        );
    }
    panel = panel.child(
        col()
            .key("links-list")
            .w_full()
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(list),
    );
    let panel = kit
        .elevate(panel, &kit.elevation.overlay)
        .modal_tx(true, |window: &mut Window, tx: &mut Tx| {
            window.run_work(WorkAct::Close, tx);
        })
        .modal_click_outside(true);
    // Beneath what opened it, or what stands where that would were anything linked.
    let beneath = if window.model.links_pill().is_some() {
        band::LINKS_KEY
    } else if window.model.git_pill().is_some() {
        band::GIT_KEY
    } else {
        crate::palette::PALETTE_BUTTON_KEY
    };
    layer.push(panel.anchored_fit(beneath, Side::Bottom, Align::End, 6.0));
}

/// A linked pull request: what it is, how it stands, and how it is watched.
fn pull_request(card: &PullRequestCard, inks: &PullRequestInks, kit: &Kit) -> El {
    let c = &kit.c;
    let named = &card.pull_request;
    let key = LinkKey::PullRequest(named.clone());
    let number = named.number;
    let ink = inks.look(card.look);
    let on = |what: &str| pull_request_key(named, what);
    let head = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(
            icon(look_icon(card.look), 14.0)
                .color(ink)
                .role("img")
                .label(card.look.word())
                .help(card.look.word()),
        )
        .child(text(format!("#{number}")).font(kit.ty.ui_medium).color(ink))
        .child(
            text(card.title.clone())
                .key(on("title"))
                .font(kit.ty.ui)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .help(card.title.clone()),
        )
        .child(icon_act(
            &EXTERNAL_ICON,
            format!("Open #{number} on GitHub"),
            "Open on GitHub",
            on("open"),
            WorkAct::Link(key.clone(), LinkAct::Open),
            kit,
        ))
        .child(icon_act(
            kit.glyph.close,
            format!("Unlink #{number}"),
            "Unlink",
            on("unlink"),
            WorkAct::Link(key.clone(), LinkAct::Unlink),
            kit,
        ));
    let shown = card.expanded.is_some();
    let mut checks = row()
        .px(5.0)
        .py(2.0)
        .gap(5.0)
        .center_y()
        .radius(kit.radius.sm);
    if let Some(reading) = card.checks {
        checks = checks.child(checks_mark(reading, 6.0, kit).a11y_hidden());
    }
    let words = card.checks.map_or("no checks", |(words, _)| words);
    let checks = kit
        .interactive(
            checks
                .child(text(words).font(kit.ty.small).color(c.text_base))
                .child(
                    icon(&parts::CHEVRON_ICON, 10.0)
                        .color(c.icon_muted)
                        .a11y_hidden(),
                ),
        )
        .key(on("checks"))
        .role("button")
        .label(format!(
            "{} of #{number}: {words}",
            if shown {
                "Hide the checks"
            } else {
                "Show the checks"
            }
        ))
        .expanded(shown)
        .on_press(does(WorkAct::Link(key.clone(), LinkAct::Checks)));
    let mut facts = row()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .flex_wrap()
        .center_y()
        .child(checks);
    for (words, role) in [card.review, card.mergeability].into_iter().flatten() {
        facts = facts.child(dot(kit)).child(
            row()
                .gap(5.0)
                .center_y()
                .child(said::dot(6.0, theme::role(kit, role)))
                .child(text(words).font(kit.ty.small).color(c.text_base)),
        );
    }
    facts = facts
        .child(dot(kit))
        .child(text(card.source).font(kit.ty.small).color(c.text_muted));
    let mut built = col()
        .key(card_key(named))
        .role("group")
        .label(format!("Pull request #{number}, {}", card.title))
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .gap(5.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .child(head)
        .child(facts);
    if let Some(checks) = &card.expanded {
        built = built.child(checks_by_name(checks, on("checks-list"), kit));
    }
    // One over and done with is watched for nothing more.
    let over = matches!(
        card.look,
        shaman_client_model::pull_request_work::PullRequestLook::Merged
            | shaman_client_model::pull_request_work::PullRequestLook::Closed
    );
    if !over || card.watch.until.is_some() {
        built = built.child(watch(card, kit));
    }
    built
}

/// A pull request's checks by name.
fn checks_by_name(reading: &ChecksReading, key: String, kit: &Kit) -> El {
    let c = &kit.c;
    let mut list = col()
        .key(key)
        .role("list")
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(6.0)
        .gap(3.0)
        .radius(kit.radius.sm)
        .fill(c.layer_01);
    match reading {
        ChecksReading::Reading => {
            list = list.child(
                row()
                    .gap(7.0)
                    .center_y()
                    .child(Spinner::new().size(11.0).color(c.icon_muted).build(kit))
                    .child(said::quiet("Reading its checks…", kit)),
            );
        }
        ChecksReading::Unknown(why) => {
            list = list.child(said::said(StatusRole::Warning, why, kit));
        }
        ChecksReading::Checks(checks) if checks.is_empty() => {
            list = list.child(said::quiet("No checks", kit));
        }
        ChecksReading::Checks(checks) => {
            for (place, check) in checks.iter().enumerate() {
                let mark = match check.role {
                    Some(StatusRole::Warning)
                        if check.state == shaman_protocol::PullRequestCheckState::Pending =>
                    {
                        checks_mark((check.word, StatusRole::Warning), 6.0, kit)
                    }
                    Some(role) => said::dot(6.0, theme::role(kit, role)),
                    None => said::dot(6.0, c.icon_muted),
                };
                list = list.child(
                    row()
                        .key(format!("check-{place}-{}", check.name))
                        .role("listitem")
                        .label(format!("{}, {}", check.name, check.word))
                        .w_full()
                        .min_w(0.0)
                        .gap(7.0)
                        .center_y()
                        .child(row().w(10.0).center().child(mark).a11y_hidden())
                        .child(
                            text(check.name.clone())
                                .font(kit.ty.small)
                                .color(c.text_base)
                                .truncate()
                                .grow(1.0)
                                .shrink()
                                .min_w(0.0),
                        )
                        .children(check.required.then(|| said::quiet("required", kit)))
                        .child(text(check.word).font(kit.ty.small).color(c.text_base)),
                );
            }
        }
    }
    list
}

/// How a pull request is watched, until when, and what starts and stops it.
fn watch(card: &PullRequestCard, kit: &Kit) -> El {
    let c = &kit.c;
    let named = &card.pull_request;
    let number = named.number;
    let key = LinkKey::PullRequest(named.clone());
    let on = |what: &str| pull_request_key(named, what);
    let mut bar = row()
        .key(on("watch-bar"))
        .w_full()
        .min_w(0.0)
        .pt(7.0)
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted);
    let Some(until) = card.watch.until else {
        bar = bar.child(said::quiet(card.watch.standing.clone(), kit).grow(1.0));
        return bar.child(changing_or(
            card.changing,
            act(
                "Watch",
                ButtonVariant::Outline,
                on("watch"),
                WorkAct::Link(key, LinkAct::Watch),
                kit,
            )
            .label(format!("Watch #{number}")),
            kit,
        ));
    };
    let holding = card.watch.holding;
    let tone = theme::role_tone(kit, StatusRole::Info);
    let mut standing = row()
        .key(on("standing"))
        .px(6.0)
        .py(2.0)
        .gap(5.0)
        .center_y()
        .min_w(0.0)
        .radius(kit.radius.sm)
        .child(watch_mark(until, holding, 13.0, kit).a11y_hidden())
        .child(
            text(card.watch.standing.clone())
                .font(if holding {
                    kit.ty.small_medium
                } else {
                    kit.ty.small
                })
                .color(if holding { c.text_base } else { c.text_muted })
                .wrap_anywhere()
                .min_w(0.0),
        );
    if holding {
        standing = standing.fill(tone.bg);
    }
    let mut toggle = row()
        .key(on("until"))
        .role("radiogroup")
        .label(format!("Watch #{number} until"))
        .gap(2.0);
    for each in [PullRequestWatchUntil::Checks, PullRequestWatchUntil::Merged] {
        toggle = toggle.child(choice(
            until_word(each),
            "radio",
            each == until,
            on(&format!("until-{}", until_word(each))),
            WorkAct::Until(named.clone(), each),
            kit,
        ));
    }
    bar.child(row().grow(1.0).min_w(0.0).child(standing))
        .child(toggle)
        .child(changing_or(
            card.changing,
            act(
                "Stop watching",
                ButtonVariant::Ghost,
                on("watch"),
                WorkAct::Link(key, LinkAct::Watch),
                kit,
            )
            .label(format!("Stop watching #{number}")),
            kit,
        ))
}

/// `control`, or that what it was pressed for is under way.
fn changing_or(changing: bool, control: El, kit: &Kit) -> El {
    if !changing {
        return control;
    }
    row()
        .key("links-changing")
        .role("status")
        .gap(6.0)
        .center_y()
        .child(Spinner::new().size(11.0).color(kit.c.icon_muted).build(kit))
        .child(said::quiet("Changing…", kit))
}

fn issue(card: &IssueCard, kit: &Kit) -> El {
    let c = &kit.c;
    let key = LinkKey::Issue(card.issue.clone());
    let on = |what: &str| issue_key(&card.issue, what);
    let open = card.state.as_ref().is_none_or(|(_, open)| *open);
    let state = card.state.as_ref().map(|(name, _)| name.clone());
    let mut line = row()
        .key(on("row"))
        .role("group")
        .label(format!("Issue {}, {}", card.key, card.title))
        .w_full()
        .min_w(0.0)
        .pl(8.0)
        .pr(4.0)
        .py(2.0)
        .gap(6.0)
        .center_y()
        .child(
            icon(&ISSUES_ICON, 13.0)
                .color(if open {
                    theme::role(kit, StatusRole::Success)
                } else {
                    c.icon_muted
                })
                .a11y_hidden(),
        )
        .child(
            text(card.key.clone())
                .font(kit.ty.small_medium)
                .color(c.text_base),
        )
        .child(
            text(card.title.clone())
                .font(kit.ty.small)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .help(card.title.clone()),
        )
        .children(state.map(|state| said::quiet(state, kit)));
    if card.changing {
        line = line.child(Spinner::new().size(11.0).color(c.icon_muted).build(kit));
    }
    line.child(icon_act(
        &EXTERNAL_ICON,
        format!("Open {} in issues", card.key),
        "Open in issues",
        on("open"),
        WorkAct::Link(key.clone(), LinkAct::Open),
        kit,
    ))
    .child(icon_act(
        kit.glyph.close,
        format!("Unlink {}", card.key),
        "Unlink",
        on("unlink"),
        WorkAct::Link(key, LinkAct::Unlink),
        kit,
    ))
}

/// The key of the choice of `kind` in the dialog.
pub(crate) const fn kind_key(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::PullRequest => "link-kind-pull-request",
        LinkKind::Issue => "link-kind-issue",
    }
}

/// The dialog taking what to link next.
fn link_form(window: &Window, form: &LinkForm, kit: &Kit, layer: &mut Vec<El>) {
    let mut kinds = row().role("radiogroup").label("What to link").gap(4.0);
    for kind in [LinkKind::PullRequest, LinkKind::Issue] {
        let chosen = kind == form.kind;
        let chip = choice(
            kind.label(),
            "radio",
            chosen,
            kind_key(kind),
            WorkAct::LinkKind,
            kit,
        );
        // Pressing what is chosen already turns to nothing else.
        kinds = kinds.child(if chosen {
            chip.on_press(|_: &mut Window| {})
        } else {
            chip
        });
    }
    let body = col()
        .w_full()
        .padding(16.0)
        .gap(10.0)
        .child(kinds)
        .child(
            TextInput::new(&window.pr.fields.link)
                .label(form.kind.label())
                .placeholder(form.kind.placeholder())
                .width(None)
                .read_only(form.is_under_way())
                .on_edit(|window: &mut Window| &mut window.pr.fields.link)
                .on_change(|window: &mut Window, _| {
                    window.work_field_edited(WorkField::LinkReference);
                })
                .on_submit(does(WorkAct::Submit))
                .build(kit)
                .key(REFERENCE_KEY),
        )
        .children(
            form.problem
                .as_ref()
                .map(|problem| parts::problem(problem, PROBLEM_KEY, kit)),
        );
    let foot = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(6.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted)
        .child(el().grow(1.0))
        .child(act(
            "Cancel",
            ButtonVariant::Ghost,
            "link-cancel",
            WorkAct::Back,
            kit,
        ))
        .child(
            Button::new(if form.is_under_way() {
                "Linking…"
            } else {
                "Link"
            })
            .variant(ButtonVariant::Contrast)
            .control_size(ControlSize::Small)
            .disabled(form.is_under_way())
            .on_press(does(WorkAct::Submit))
            .build(kit)
            .key(LINK_KEY)
            // What was written may have to be put right.
            .preserve_focus_on_press(true),
        );
    Sheet {
        prefix: "link",
        title: "Link to this session",
        mark: &LINK_ICON,
        about: None,
        width: 460.0,
        window: window.viewport[1],
        body,
        foot,
        on_key: |window, ev, tx| super::sheet_key(window, ev, tx, WorkAct::Back),
    }
    .draw(kit, layer);
}
