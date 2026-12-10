//! The trailing end of the band: the pull request or issue the open Session is told by, which drops its links beneath
//! it, and what the Worktree's branch most wants done, with a menu of everything that may be. The first is there only
//! where the Session links anything; the menu links something to one that does not yet. Short of room, each gives up its
//! words before its marks.

use rune::{Cursor, El, el, icon, row, text};
use rune_kit::{Kit, Menu, MenuItem, Placement, Spinner};
use shaman_client_model::checkouts_and_paths::{CheckoutStateForm, CheckoutStateLabel};
use shaman_client_model::client::{GitPill, LinksPill};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::pull_request_work::{GIT_ACTIONS, LINKS_AND_WATCHES, until_word};
use shaman_client_model::status::StatusRole;

use super::invokes;
use super::parts::{
    BRANCH_ICON, CHEVRON_ICON, COMMIT_ICON, LINK_ICON, PR_ICON, PUSH_ICON, checks_mark,
    least_branch, look_icon, pull_request_words, watch_mark, width,
};
use crate::issues::ISSUES_ICON;
use crate::platform::Controls;
use crate::theme::{self, PullRequestInks};
use crate::window::Window;

/// The key of what the open Session links, which its list drops beneath.
pub(crate) const LINKS_KEY: &str = "band-links";
/// The key of both halves of the git button, of what it does, and of what opens its menu.
pub(crate) const GIT_KEY: &str = "band-git";
pub(crate) const GIT_ACT_KEY: &str = "band-git-act";
pub(crate) const GIT_MENU_KEY: &str = "band-git-menu";

/// What the band's header always keeps of the Title, and what stands beside it: the Icon, and the gaps between.
pub(crate) const TITLE_LEAST: f32 = 88.0;
const HEADER_BESIDE: f32 = 64.0;
/// What else the band holds: its own padding, the Command Palette's button and the Aside's toggle, each with its gap.
const REST: f32 = 84.0;
/// The most what the Aside's reading of the context takes while the Aside is shut, and the software update's pill.
const SIDEBAR_TOGGLE: f32 = 36.0;
const CONTEXT_PILL: f32 = 150.0;
const UPDATE_PILL: f32 = 130.0;

/// What the band has room to say. The Title is cut first, to what it always keeps; then these go, each before the one
/// beneath it.
#[derive(Clone, Copy)]
pub(crate) struct Fit {
    /// The open Session's Workspace, in the header.
    pub(crate) workspace: bool,
    /// Until when the pull request told of is watched.
    until: bool,
    /// What the git button would do.
    words: bool,
}

impl Fit {
    const STEPS: [Fit; 4] = [
        Fit::saying(true, true, true),
        Fit::saying(false, true, true),
        Fit::saying(false, false, true),
        Fit::saying(false, false, false),
    ];

    const fn saying(workspace: bool, until: bool, words: bool) -> Fit {
        Fit {
            workspace,
            until,
            words,
        }
    }

    /// The most that has room in the band as it is now.
    pub(crate) fn of(window: &Window, kit: &Kit, controls: Controls) -> Fit {
        let [all, .., least] = Fit::STEPS;
        let Some(header) = window.model.session_header() else {
            return all;
        };
        let small = kit.ty.small;
        let mut room = room(window) - controls.trailing - REST;
        if !window.panes.sidebar.is_open() {
            // The window's own controls and the Sidebar's toggle stand in it then.
            room -= controls.leading + SIDEBAR_TOGGLE;
        }
        if crate::aside::context::band_fallback_pill(window, kit).is_some() {
            room -= CONTEXT_PILL;
        }
        if crate::update::band::pill(window, kit).is_some() {
            room -= UPDATE_PILL;
        }
        let mut header_least = HEADER_BESIDE + TITLE_LEAST;
        if let Some(remote) = &header.remote {
            header_least += 35.0 + width(remote, small);
        }
        if let Some(reading) = header.checkout {
            let branch = CheckoutStateLabel::spell(reading, CheckoutStateForm::Standing).text();
            header_least += 17.0 + least_branch(&branch, small);
        }
        let workspace = 19.0 + width(&header.workspace_name, small);
        let links = window.model.links_pill();
        let git = window.model.git_pill();
        Fit::STEPS
            .into_iter()
            .find(|fit| {
                let said = header_least
                    + if fit.workspace { workspace } else { 0.0 }
                    + links
                        .as_ref()
                        .map_or(0.0, |pill| links_width(pill, fit.until, kit))
                    + git
                        .as_ref()
                        .map_or(0.0, |pill| git_width(pill, fit.words, kit));
                said <= room
            })
            .unwrap_or(least)
    }
}

/// How wide [`links`] stands, with the gap after it.
fn links_width(pill: &LinksPill, until: bool, kit: &Kit) -> f32 {
    let (small, medium) = (kit.ty.small, kit.ty.small_medium);
    let (named, more) = match pill {
        LinksPill::PullRequest {
            number,
            checks,
            watch,
            more,
            ..
        } => {
            let checks = if checks.is_some() { 15.0 } else { 0.0 };
            let watch = watch.map_or(0.0, |(until_when, _)| {
                18.0 + if until {
                    5.0 + width(until_word(until_when), small)
                } else {
                    0.0
                }
            });
            (width(&format!("#{number}"), medium) + checks + watch, *more)
        }
        LinksPill::Issue { key, more } => (width(key, medium).min(140.0), *more),
    };
    let more = if more > 0 {
        5.0 + width(&format!("+{more}"), small)
    } else {
        0.0
    };
    // Its padding, its mark and what says it opens.
    18.0 + 17.0 + named + more + 16.0 + GAP
}

/// How wide [`git`] stands, with the gap after it.
fn git_width(pill: &GitPill, words: bool, kit: &Kit) -> f32 {
    let words = if words {
        5.0 + width(&git_words(pill), kit.ty.small_medium)
    } else {
        0.0
    };
    2.0 + 28.0 + words + 1.0 + 21.0 + GAP
}

/// The gap between what the band holds at its end.
const GAP: f32 = 8.0;

/// What the git button says with room for words.
fn git_words(pill: &GitPill) -> String {
    match pill {
        GitPill::Running(phase) => format!("{phase}…"),
        GitPill::Offer(Some(_)) => pill.label().to_owned(),
        GitPill::Offer(None) => GIT_ACTIONS.to_owned(),
    }
}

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
    ("Push branch…", &PUSH_ICON, SemanticCommandId::GitPush),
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
pub(crate) fn cluster(window: &Window, fit: Fit, kit: &Kit, layer: &mut Vec<El>) -> Vec<El> {
    if window.metrics.is_open() || window.issues_open() {
        return Vec::new();
    }
    let links = window
        .model
        .links_pill()
        .map(|pill| links(window, &pill, fit.until, kit));
    let git = window
        .model
        .git_pill()
        .map(|pill| git(window, &pill, fit.words, kit, layer));
    links.into_iter().chain(git).collect()
}

fn links(window: &Window, pill: &LinksPill, says_until: bool, kit: &Kit) -> El {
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
    let (mut called, more) = match pill {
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
            if let Some(checks) = checks {
                line = line.child(checks_mark(*checks, 6.0, kit).key("band-links-checks"));
            }
            if let Some((until, holding)) = watch {
                line = line.child(watch_mark(*until, *holding, 13.0, kit).key("band-links-watch"));
                if says_until {
                    line = line.child(
                        text(until_word(*until))
                            .key("band-links-until")
                            .font(kit.ty.small)
                            .color(c.text_base),
                    );
                }
            }
            (pull_request_words(*number, *look, *checks, *watch), more)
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
            (format!("Issue {key}"), more)
        }
    };
    if *more > 0 {
        line = line.child(
            text(format!("+{more}"))
                .key("band-links-more")
                .font(kit.ty.small)
                .color(c.text_base),
        );
        called.push_str(&format!(", and {more} more"));
    }
    line = line.child(icon(&CHEVRON_ICON, 11.0).color(c.icon_muted).a11y_hidden());
    kit.interactive(line)
        .key(LINKS_KEY)
        .role("button")
        .label(called)
        .help(LINKS_AND_WATCHES)
        .expanded(open)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .on_press(invokes(SemanticCommandId::LinksToggle))
}

fn git(window: &Window, pill: &GitPill, says: bool, kit: &Kit, layer: &mut Vec<El>) -> El {
    let c = &kit.c;
    let (mark, called) = match pill {
        GitPill::Running(phase) => (
            Spinner::new()
                .size(11.0)
                .color(theme::role(kit, StatusRole::Info))
                .build(kit),
            format!("{GIT_ACTIONS}: {} is running", phase.to_lowercase()),
        ),
        GitPill::Offer(Some(_)) => (
            icon(&COMMIT_ICON, 12.0).color(c.icon_base),
            pill.label().to_owned(),
        ),
        GitPill::Offer(None) => (
            icon(&COMMIT_ICON, 12.0).color(c.icon_muted),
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
    if says {
        act = act.child(
            text(git_words(pill))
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
