//! The trailing end of the band: the pull request or issue the open Session is told by, which drops its links beneath
//! it, and what the Worktree's branch most wants done, with a menu of everything that may be. The first is there only
//! where the Session links anything; the menu links something to one that does not yet. Short of room, each gives up its
//! words before its marks.

use rune::{Cursor, El, el, icon, row, text};
use rune_kit::{Kit, Menu, MenuItem, Placement, Spinner};
use shaman_client_model::client::{GitPill, LinksPill};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::pull_request_work::{GIT_ACTIONS, LINKS_AND_WATCHES, until_word};
use shaman_client_model::status::StatusRole;

use super::invokes;
use super::parts::{
    BRANCH_ICON, CHEVRON_ICON, COMMIT_ICON, LINK_ICON, PR_ICON, PUSH_ICON, checks_mark, look_icon,
    watch_mark, watch_words,
};
use crate::issues::ISSUES_ICON;
use crate::theme::{self, PullRequestInks};
use crate::window::Window;

/// The key of what the open Session links, which its list drops beneath.
pub(crate) const LINKS_KEY: &str = "band-links";
/// The key of both halves of the git button, of what it does, and of what opens its menu.
pub(crate) const GIT_KEY: &str = "band-git";
pub(crate) const GIT_ACT_KEY: &str = "band-git-act";
pub(crate) const GIT_MENU_KEY: &str = "band-git-menu";

/// The narrowest band each says more in: the git button what it would do, and the pill until when it watches.
const WORDS_FROM: f32 = 880.0;
const MORE_FROM: f32 = 720.0;

/// The git button's menu: what each entry is called, its mark and the command it invokes.
const MENU: [(&str, &rune::Icon, SemanticCommandId); 5] = [
    (
        "Commit, push & PR…",
        &PR_ICON,
        SemanticCommandId::GitCommitPushPullRequest,
    ),
    (
        "Commit & push…",
        &PUSH_ICON,
        SemanticCommandId::GitCommitPush,
    ),
    ("Commit…", &COMMIT_ICON, SemanticCommandId::GitCommit),
    ("Push branch", &PUSH_ICON, SemanticCommandId::GitPush),
    (
        "Create pull request…",
        &PR_ICON,
        SemanticCommandId::GitPullRequest,
    ),
];
const LINKING: [(&str, &rune::Icon, SemanticCommandId); 2] = [
    (
        "Link pull request or issue…",
        &LINK_ICON,
        SemanticCommandId::LinkAdd,
    ),
    (
        crate::pickers::CHECK_OUT_PULL_REQUEST,
        &BRANCH_ICON,
        SemanticCommandId::PullRequestCheckout,
    ),
];

/// The key of the menu's entry invoking `id`.
pub(crate) fn entry_key(id: SemanticCommandId) -> String {
    format!("band-git-{}", id.as_str())
}

/// How wide the band is, beside the Sidebar.
fn room(window: &Window) -> f32 {
    let sidebar = &window.panes.sidebar;
    window.layout_width
        - if sidebar.is_open() {
            sidebar.width()
        } else {
            0.0
        }
}

/// What the band says of the open Session's work, in order, the menu open in `layer`.
pub(crate) fn cluster(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> Vec<El> {
    if window.metrics.is_open() || window.issues_open() {
        return Vec::new();
    }
    let room = room(window);
    let links = window
        .model
        .links_pill()
        .map(|pill| links(window, &pill, room, kit));
    let git = window
        .model
        .git_pill()
        .map(|pill| git(window, &pill, room, kit, layer));
    links.into_iter().chain(git).collect()
}

fn links(window: &Window, pill: &LinksPill, room: f32, kit: &Kit) -> El {
    let c = &kit.c;
    let open = matches!(
        window.model.work().sheet(),
        Some(shaman_client_model::pull_request_work::WorkSheet::Links(sheet)) if sheet.form.is_none()
    );
    let mut line = row()
        .h(24.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .radius(kit.radius.sm)
        .fill(if open { c.layer_02 } else { c.layer_01 })
        .border(1.0, c.border_base);
    let mut called = Vec::new();
    let more = match pill {
        LinksPill::PullRequest {
            number,
            look,
            checks,
            watch,
            more,
        } => {
            let ink = PullRequestInks::of(kit).look(*look);
            line = line
                .child(icon(look_icon(*look), 12.0).color(ink).a11y_hidden())
                .child(
                    text(format!("#{number}"))
                        .key("band-links-number")
                        .font(kit.ty.small_medium)
                        .color(ink),
                );
            called.push(format!("Pull request #{number}"));
            called.push(look.word().to_lowercase());
            if let Some(checks) = checks {
                line = line.child(checks_mark(*checks, 6.0, kit).key("band-links-checks"));
                called.push(checks.0.to_owned());
            }
            if let Some((until, holding)) = watch {
                line = line.child(watch_mark(*until, *holding, 13.0, kit).key("band-links-watch"));
                if room >= MORE_FROM {
                    line = line.child(
                        text(until_word(*until))
                            .key("band-links-until")
                            .font(kit.ty.small)
                            .color(c.text_base),
                    );
                }
                called.push(watch_words(*until, *holding).to_lowercase());
            }
            more
        }
        LinksPill::Issue { key, more } => {
            line = line
                .child(icon(&ISSUES_ICON, 12.0).color(c.icon_base).a11y_hidden())
                .child(
                    text(key.clone())
                        .key("band-links-number")
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .truncate()
                        .max_w(140.0),
                );
            called.push(format!("Issue {key}"));
            more
        }
    };
    if *more > 0 {
        line = line.child(
            text(format!("+{more}"))
                .key("band-links-more")
                .font(kit.ty.small)
                .color(c.text_base),
        );
        called.push(format!("and {more} more"));
    }
    line = line.child(icon(&CHEVRON_ICON, 11.0).color(c.icon_muted).a11y_hidden());
    kit.interactive(line)
        .key(LINKS_KEY)
        .role("button")
        .label(called.join(", "))
        .help(LINKS_AND_WATCHES)
        .expanded(open)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .on_press(invokes(SemanticCommandId::LinksToggle))
}

fn git(window: &Window, pill: &GitPill, room: f32, kit: &Kit, layer: &mut Vec<El>) -> El {
    let c = &kit.c;
    let (mark, words, called) = match pill {
        GitPill::Running(phase) => (
            Spinner::new()
                .size(11.0)
                .color(theme::role(kit, StatusRole::Info))
                .build(kit),
            format!("{phase}…"),
            format!("{GIT_ACTIONS}: {} is running", phase.to_lowercase()),
        ),
        GitPill::Offer(Some(_)) => (
            icon(&COMMIT_ICON, 12.0).color(c.icon_base),
            pill.label().to_owned(),
            pill.label().to_owned(),
        ),
        GitPill::Offer(None) => (
            icon(&COMMIT_ICON, 12.0).color(c.icon_muted),
            GIT_ACTIONS.to_owned(),
            GIT_ACTIONS.to_owned(),
        ),
    };
    let wanted = !matches!(pill, GitPill::Offer(None));
    let mut act = row()
        .h(22.0)
        .px(8.0)
        .gap(5.0)
        .center_y()
        .child(mark.a11y_hidden());
    if room >= WORDS_FROM {
        act = act.child(
            text(words)
                .key("band-git-words")
                .font(kit.ty.small_medium)
                .color(if wanted { c.text_base } else { c.text_muted }),
        );
    }
    let act = kit
        .interactive(act)
        .key(GIT_ACT_KEY)
        .role("button")
        .label(called.clone())
        .help(called)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        // What stopped part way is turned back to rather than begun anew, and so is what runs.
        .on_press(invokes(SemanticCommandId::GitActionsToggle));
    let open = window.pr.menu_open;
    let trigger = kit
        .interactive(
            row()
                .h(22.0)
                .px(5.0)
                .center_y()
                .child(icon(&CHEVRON_ICON, 11.0).color(c.icon_muted).a11y_hidden()),
        )
        .key(GIT_MENU_KEY)
        .role("button")
        .label("More git actions")
        .help("More git actions")
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .on_press(|window: &mut Window| window.pr.menu_open = !window.pr.menu_open);
    let mut menu = Menu::new("git-menu")
        .label(GIT_ACTIONS)
        .trigger(trigger)
        .placement(Placement::BottomEnd)
        .min_width(230.0)
        .open(open)
        .on_close_tx(|window: &mut Window, _| window.pr.menu_open = false);
    for (part, entries) in [&MENU[..], &LINKING[..]].into_iter().enumerate() {
        if part > 0 {
            menu = menu.separator();
        }
        for (words, mark, id) in entries {
            let id = *id;
            menu = menu.item(
                MenuItem::new(*words)
                    .key(entry_key(id))
                    .icon(mark)
                    .on_select_tx(move |window: &mut Window, tx| {
                        window.pr.menu_open = false;
                        window.run_command(id, tx);
                    }),
            );
        }
    }
    row()
        .key(GIT_KEY)
        .h(24.0)
        .center_y()
        .radius(kit.radius.sm)
        .clip_rounded(kit.radius.sm)
        .fill(c.layer_01)
        .border(1.0, c.border_base)
        .child(act)
        .child(el().w(1.0).h(14.0).fill(c.border_base).a11y_hidden())
        .child(menu.build(kit, layer))
}
