//! Checking a pull request out to begin a Session on, a dialog over the window: which one, found from what is written;
//! what it is, and whether pushing from its branch reaches it; and where it goes. What it comes to is the Landing,
//! standing where the pull request was checked out with it attached.

use rune::{El, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner, TextInput};
use shaman_client_model::pull_request_work::{
    CHECK_OUT_PULL_REQUEST, CheckoutDestination, CheckoutSheet, FoundPullRequest,
    REFERENCE_PLACEHOLDER, WorkField,
};
use shaman_client_model::status::StatusRole;

use super::parts::{self, BRANCH_ICON, Sheet, act, checks_mark, dot, heading, look_pill};
use super::{WorkAct, does};
use crate::issues::parts as said;
use crate::theme::{self, PullRequestInks};
use crate::window::Window;

#[cfg(test)]
pub(crate) const DIALOG_KEY: &str = "checkout-dialog";
pub(crate) const REFERENCE_KEY: &str = "checkout-reference";
pub(crate) const SUBMIT_KEY: &str = "checkout-submit";
pub(crate) const FOUND_KEY: &str = "checkout-found";
pub(crate) const FORK_KEY: &str = "checkout-fork";
pub(crate) const PROBLEM_KEY: &str = "checkout-problem";

/// The key of the choice of `destination`.
pub(crate) const fn destination_key(destination: CheckoutDestination) -> &'static str {
    match destination {
        CheckoutDestination::ReuseWorktree => "checkout-into-its-worktree",
        CheckoutDestination::NewWorktree => "checkout-into-new-worktree",
        CheckoutDestination::Local => "checkout-into-this-worktree",
    }
}

pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let work = window.model.work();
    let Some(sheet) = work.checkout() else {
        return;
    };
    let found = sheet.found();
    let busy = sheet.is_finding() || sheet.is_checking_out();
    let mut body = col().w_full().min_w(0.0).padding(16.0).gap(12.0).child(
        TextInput::new(&window.pr.fields.checkout)
            .label("Pull request")
            .placeholder(REFERENCE_PLACEHOLDER)
            .width(None)
            .read_only(sheet.is_checking_out())
            .on_edit(|window: &mut Window| &mut window.pr.fields.checkout)
            .on_change(|window: &mut Window, _| {
                window.work_field_edited(WorkField::CheckoutReference);
            })
            .on_submit(does(WorkAct::Submit))
            .build(kit)
            .key(REFERENCE_KEY),
    );
    if let Some(found) = &found {
        body = body
            .child(summary(found, kit))
            .child(destinations(window, sheet, kit));
    }
    if let Some(problem) = sheet.problem() {
        body = body.child(parts::problem(problem, PROBLEM_KEY, kit));
    }
    let working = if sheet.is_checking_out() {
        Some("Checking it out…")
    } else if sheet.is_finding() {
        Some("Finding it…")
    } else {
        None
    };
    let mut foot = row()
        .w_full()
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .center_y()
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_muted);
    foot = match working {
        Some(words) => foot.child(
            row()
                .key("checkout-working")
                .role("status")
                .grow(1.0)
                .gap(7.0)
                .center_y()
                .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
                .child(said::quiet(words, kit)),
        ),
        None => foot.child(el().grow(1.0)),
    };
    foot = foot
        .child(act(
            "Cancel",
            ButtonVariant::Ghost,
            "checkout-cancel",
            WorkAct::Close,
            kit,
        ))
        .child(
            Button::new(if found.is_some() { "Check out" } else { "Find" })
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Small)
                .disabled(busy)
                .on_press(does(WorkAct::Submit))
                .build(kit)
                .key(SUBMIT_KEY)
                // What was written may have to be put right.
                .preserve_focus_on_press(true),
        );
    Sheet {
        prefix: "checkout",
        title: CHECK_OUT_PULL_REQUEST,
        mark: &BRANCH_ICON,
        about: sheet.from.origin.remote_name().map(|remote| {
            format!(
                "on {}",
                shaman_client_model::issues::plain::one_line(remote)
            )
        }),
        width: 600.0,
        window: window.viewport[1],
        body,
        foot,
        on_key: |window, ev, tx| super::sheet_key(window, ev, tx, WorkAct::Close),
        shut_outside: true,
    }
    .draw(kit, layer);
}

/// The pull request found: what it is, its branches and who wrote it, how its checks stand, and, where its head is in a
/// fork, that and whether pushing reaches it.
fn summary(found: &FoundPullRequest, kit: &Kit) -> El {
    let c = &kit.c;
    let inks = PullRequestInks::of(kit);
    let mut head = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(look_pill(found.look, &inks, kit))
        .child(
            text(format!(
                "{}#{}",
                found.pull_request.repository, found.pull_request.number
            ))
            .font(kit.ty.small)
            .color(c.text_muted)
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0),
        );
    if let Some(checks) = found.checks {
        head = head
            .child(checks_mark(checks, 6.0, kit).a11y_hidden())
            .child(text(checks.0).font(kit.ty.small).color(c.text_base));
    } else {
        head = head.child(said::quiet("no checks", kit));
    }
    let mut facts = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .child(
            text(format!("{} → {}", found.head, found.base))
                .key("checkout-branches")
                .font(kit.ty.small)
                .color(c.text_base)
                .wrap_anywhere()
                .min_w(0.0),
        );
    if let Some(author) = &found.author {
        facts = facts.child(dot(kit)).child(
            text(format!("by @{author}"))
                .font(kit.ty.small)
                .color(c.text_muted),
        );
    }
    let mut card = col()
        .key(FOUND_KEY)
        .role("group")
        .label(format!(
            "Pull request #{}, {}",
            found.pull_request.number, found.title
        ))
        .w_full()
        .min_w(0.0)
        .padding(12.0)
        .gap(7.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .child(head)
        .child(
            text(found.title.clone())
                .key("checkout-title-found")
                .font(kit.ty.ui_medium)
                .color(c.text_base)
                .wrap_anywhere()
                .min_w(0.0),
        )
        .child(facts);
    if let Some(fork) = &found.fork {
        let role = if fork.pushable {
            StatusRole::Info
        } else {
            StatusRole::Warning
        };
        let tone = theme::role_tone(kit, role);
        card = card.child(
            row()
                .key(FORK_KEY)
                .w_full()
                .min_w(0.0)
                .px(8.0)
                .py(6.0)
                .gap(8.0)
                .center_y()
                .radius(kit.radius.sm)
                .fill(tone.bg)
                .child(said::pill(
                    Some(
                        icon(&BRANCH_ICON, 11.0)
                            .color(theme::role(kit, role))
                            .a11y_hidden(),
                    ),
                    "Fork",
                    kit,
                ))
                .child(
                    text(fork.words())
                        .key("checkout-fork-words")
                        .font(kit.ty.small)
                        .color(c.text_base)
                        .wrap_anywhere()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }
    card
}

fn destinations(window: &Window, sheet: &CheckoutSheet, kit: &Kit) -> El {
    let c = &kit.c;
    let edge = theme::control_edge(kit);
    let mut list = col()
        .role("radiogroup")
        .label("Check out into")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(heading("Check out into", kit));
    for offered in window.model.work().destinations() {
        let ring = el()
            .size(14.0, 14.0)
            .center()
            .radius(7.0)
            .border(1.0, edge)
            .children(
                offered
                    .chosen
                    .then(|| el().size(6.0, 6.0).radius(3.0).fill(c.icon_base)),
            )
            .a11y_hidden();
        let mut words = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
            text(offered.label.clone())
                .font(kit.ty.ui)
                .color(c.text_base)
                .wrap_anywhere()
                .min_w(0.0),
        );
        if let Some(caution) = offered.caution {
            words = words.child(row().w_full().min_w(0.0).child(said::said(
                StatusRole::Warning,
                &super::parts::sentence(caution),
                kit,
            )));
        }
        let line = row()
            .key(destination_key(offered.destination))
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(8.0)
            .gap(10.0)
            .center_y()
            .radius(kit.radius.md)
            .border(
                1.0,
                if offered.chosen {
                    c.border_strong
                } else {
                    c.border_muted
                },
            )
            .child(ring)
            .child(words);
        let line = if offered.chosen {
            line.fill(c.layer_02)
        } else {
            kit.interactive(line)
        };
        let mut line = line
            .role("radio")
            .label(offered.label)
            .checked(offered.chosen)
            .focusable(true)
            .disabled(sheet.is_checking_out())
            .on_press(does(WorkAct::Destination(offered.destination)));
        if let Some(caution) = offered.caution {
            line = line.description(caution);
        }
        list = list.child(line);
    }
    list
}
