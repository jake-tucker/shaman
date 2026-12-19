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
    BRANCH_ICON, CHEVRON_ICON, COMMIT_ICON, LINK_ICON, PR_ICON, PUSH_ICON, checks_mark,
    checks_width, look_icon, pull_request_words, watch_mark, width,
};
use crate::issues::ISSUES_ICON;
use crate::theme::{self, PullRequestInks};
use crate::window::Window;

/// The key of what the open Session links, which its list drops beneath.
pub(crate) const LINKS_KEY: &str = "band-links";
/// The key of both halves of the git button, of what it does, and of what opens its menu.
pub(crate) const GIT_KEY: &str = "band-git";
/// The key of the two together.
pub(crate) const WORK_KEY: &str = "band-work";
pub(crate) const GIT_ACT_KEY: &str = "band-git-act";
pub(crate) const GIT_MENU_KEY: &str = "band-git-menu";

/// What the band's header keeps of the Title while anything else can give way, and the least it ever does.
pub(crate) const TITLE_LEAST: f32 = 88.0;
const TITLE_FEWEST: f32 = 36.0;

/// How the pill and the button are laid out: what pads each, what parts what they hold, and each mark's size.
const PAD: f32 = 8.0;
const GAP: f32 = 5.0;
const MARK: f32 = 12.0;
const CHECKS: f32 = 6.0;
const WATCH: f32 = 13.0;
const CHEVRON: f32 = 11.0;
const CHEVRON_PAD: f32 = 5.0;
const RULE: f32 = 1.0;
const KEY_MOST: f32 = 140.0;
/// What parts the pill from the button, and the two from the header, as Rune's toolbar parts what it holds.
const APART: f32 = 4.0;
const CLEAR: f32 = 16.0;

/// Where the header and the work beside it were last laid out in the band, which is what the window's own controls, the
/// Sidebar and whatever else the band holds have left them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Span {
    /// Where the header begins.
    pub(crate) from: Option<f32>,
    /// Where the work ends, or would were there any.
    pub(crate) to: Option<f32>,
    /// How wide what stands between the two is, the gap after it included.
    pub(crate) between: f32,
}

impl Span {
    /// The room the two have, as `window` is drawn now.
    fn room(&self, window: &Window, kit: &Kit) -> Option<f32> {
        let between =
            crate::aside::context::band_fallback_pill(window, kit).map_or(0.0, |_| self.between);
        Some(self.to? - self.from? - between - CLEAR)
    }
}

/// What the band has room to say. The Title is cut first, to [`TITLE_LEAST`]; then each of these goes before the one
/// beneath it, so that the branch is always left enough to be told by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Fit {
    /// The open Session's Workspace, in the header.
    pub(crate) workspace: bool,
    /// Until when the pull request told of is watched.
    until: bool,
    /// What the git button would do.
    words: bool,
    /// How the pull request's checks stand, and that it is watched.
    marks: bool,
    /// The least of the Title that is kept.
    pub(crate) title: f32,
    /// How many more the Session links.
    count: bool,
    /// The open Session's Icon.
    pub(crate) icon: bool,
    /// The mark of how the pull request stands, whose number is in the same ink.
    look: bool,
}

impl Fit {
    pub(crate) const ALL: Fit = Fit {
        workspace: true,
        until: true,
        words: true,
        marks: true,
        title: TITLE_LEAST,
        count: true,
        icon: true,
        look: true,
    };

    /// Everything, then with one thing less each.
    const STEPS: [Fit; 9] = {
        let mut steps = [Fit::ALL; 9];
        let mut step = 1;
        while step < steps.len() {
            let mut fit = steps[step - 1];
            match step {
                1 => fit.workspace = false,
                2 => fit.until = false,
                3 => fit.words = false,
                4 => fit.marks = false,
                5 => fit.title = TITLE_FEWEST,
                6 => fit.count = false,
                7 => fit.icon = false,
                _ => fit.look = false,
            }
            steps[step] = fit;
            step += 1;
        }
        steps
    };

    /// The most that has room in the band, by where it was last laid out.
    pub(crate) fn of(window: &Window, kit: &Kit) -> Fit {
        let (Some(resolved), Some(room)) = (
            crate::band::resolved(window),
            window.pr.span.room(window, kit),
        ) else {
            return Fit::ALL;
        };
        let [.., least] = Fit::STEPS;
        Fit::STEPS
            .into_iter()
            .find(|fit| {
                crate::band::least_width(window, &resolved.band.header, *fit, kit)
                    + work_width_for(
                        resolved.band.links.as_ref(),
                        resolved.band.git.as_ref(),
                        *fit,
                        kit,
                    )
                    <= room
            })
            .unwrap_or(least)
    }
}

/// How wide [`cluster`] stands.
#[cfg(test)]
pub(crate) fn work_width(window: &Window, fit: Fit, kit: &Kit) -> f32 {
    let resolved = crate::band::resolved(window);
    work_width_for(
        resolved.as_ref().and_then(|r| r.band.links.as_ref()),
        resolved.as_ref().and_then(|r| r.band.git.as_ref()),
        fit,
        kit,
    )
}

fn work_width_for(links: Option<&LinksPill>, git: Option<&GitPill>, fit: Fit, kit: &Kit) -> f32 {
    let links = links.map(|pill| links_width(pill, fit, kit));
    let git = git.map(|pill| git_width(pill, fit.words, kit));
    let apart = if links.is_some() && git.is_some() {
        APART
    } else {
        0.0
    };
    links.unwrap_or_default() + apart + git.unwrap_or_default()
}

/// How wide [`links`] stands.
fn links_width(pill: &LinksPill, fit: Fit, kit: &Kit) -> f32 {
    let (small, medium) = (kit.ty.small, kit.ty.small_medium);
    let mut held = vec![CHEVRON];
    let more = match pill {
        LinksPill::PullRequest {
            number,
            checks,
            watch,
            more,
            ..
        } => {
            held.extend(fit.look.then_some(MARK));
            held.push(width(&format!("#{number}"), medium));
            if fit.marks {
                held.extend(checks.map(|checks| checks_width(checks, CHECKS)));
                held.extend(watch.map(|_| WATCH));
            }
            if let Some((until, _)) = watch
                && fit.until
            {
                held.push(width(until_word(*until), small));
            }
            *more
        }
        LinksPill::Issue { key, more } => {
            held.push(MARK);
            held.push(width(key, medium).min(KEY_MOST));
            *more
        }
    };
    if more > 0 && fit.count {
        held.push(width(&format!("+{more}"), small));
    }
    2.0 * PAD + held.iter().sum::<f32>() + GAP * (held.len() - 1) as f32
}

/// How wide [`git`] stands.
fn git_width(pill: &GitPill, words: bool, kit: &Kit) -> f32 {
    let mark = match pill {
        GitPill::Running(_) => RUNNING,
        GitPill::Offer(_) => MARK,
    };
    let words = if words {
        GAP + width(&git_words(pill), kit.ty.small_medium)
    } else {
        0.0
    };
    2.0 * PAD + mark + words + RULE + 2.0 * CHEVRON_PAD + CHEVRON
}

/// The size of what turns while a git action runs.
const RUNNING: f32 = 11.0;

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

/// What the band says of the open Session's work, in order, the menu open in `layer`. Where it says nothing its place
/// is kept all the same, taking no room: what one Session leaves is measured for it, and never for the one before.
pub(crate) fn cluster(window: &Window, fit: Fit, kit: &Kit, layer: &mut Vec<El>) -> El {
    let elsewhere = window.metrics.is_open() || window.issues_open() || window.network_map_open();
    let resolved = (!elsewhere)
        .then(|| crate::band::resolved(window))
        .flatten();
    let is_live = resolved.as_ref().is_some_and(|r| r.is_live);
    let links = resolved
        .as_ref()
        .and_then(|r| r.band.links.as_ref())
        .map(|pill| links(window, pill, fit, is_live, kit));
    let git = resolved
        .as_ref()
        .and_then(|r| r.band.git.as_ref())
        .map(|pill| git(window, pill, fit.words, is_live, kit, layer));
    let mut work = row().key(WORK_KEY).gap(APART).center_y();
    if links.is_none() && git.is_none() {
        // The gap the toolbar parts it by is taken back.
        work = work.w(0.0).ml(-APART);
    }
    work.children(links)
        .children(git)
        .on_layout(|window: &mut Window, [x, _, width, _]| {
            window.pr.span.to = Some(x + width);
        })
}

fn links(window: &Window, pill: &LinksPill, fit: Fit, is_live: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let open = matches!(
        window.model.work().sheet(),
        Some(shaman_client_model::pull_request_work::WorkSheet::Links(sheet)) if sheet.form.is_none()
    );
    let mut line = row()
        .h(24.0)
        .px(PAD)
        .gap(GAP)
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
                .children(
                    fit.look
                        .then(|| icon(look_icon(*look), MARK).color(ink).a11y_hidden()),
                )
                .child(
                    text(format!("#{number}"))
                        .key("band-links-number")
                        .font(kit.ty.small_medium)
                        .color(ink),
                );
            if let Some(checks) = checks.as_ref().filter(|_| fit.marks) {
                line = line.child(checks_mark(*checks, CHECKS, kit).key("band-links-checks"));
            }
            if let Some((until, holding)) = watch {
                if fit.marks {
                    let mark = watch_mark(*until, *holding, WATCH, kit);
                    line = line.child(mark.key("band-links-watch"));
                }
                if fit.until {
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
                .child(icon(&ISSUES_ICON, MARK).color(c.icon_base).a11y_hidden())
                .child(
                    text(key.clone())
                        .key("band-links-number")
                        .font(kit.ty.small_medium)
                        .color(c.text_base)
                        .truncate()
                        .max_w(KEY_MOST),
                );
            (format!("Issue {key}"), more)
        }
    };
    if *more > 0 {
        line = line.children(fit.count.then(|| {
            text(format!("+{more}"))
                .key("band-links-more")
                .font(kit.ty.small)
                .color(c.text_base)
        }));
        called.push_str(&format!(", and {more} more"));
    }
    line = line.child(
        icon(&CHEVRON_ICON, CHEVRON)
            .color(c.icon_muted)
            .a11y_hidden(),
    );
    kit.interactive(line)
        .key(LINKS_KEY)
        .role("button")
        .label(called)
        .help(LINKS_AND_WATCHES)
        .expanded(open)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .on_press(move |window: &mut Window, tx: &mut rune::Tx| {
            if is_live {
                invokes(SemanticCommandId::LinksToggle)(window, tx);
            }
        })
}

fn git(
    window: &Window,
    pill: &GitPill,
    says: bool,
    is_live: bool,
    kit: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let c = &kit.c;
    let (mark, called) = match pill {
        GitPill::Running(phase) => (
            Spinner::new()
                .size(RUNNING)
                .color(theme::role(kit, StatusRole::Info))
                .build(kit),
            format!("{GIT_ACTIONS}: {} is running", phase.to_lowercase()),
        ),
        GitPill::Offer(Some(_)) => (
            icon(&COMMIT_ICON, MARK).color(c.icon_base),
            pill.label().to_owned(),
        ),
        GitPill::Offer(None) => (
            icon(&COMMIT_ICON, MARK).color(c.icon_muted),
            GIT_ACTIONS.to_owned(),
        ),
    };
    let wanted = !matches!(pill, GitPill::Offer(None));
    let mut act = row()
        .h(22.0)
        .px(PAD)
        .gap(GAP)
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
        .on_press(move |window: &mut Window, tx: &mut rune::Tx| {
            if is_live {
                invokes(SemanticCommandId::GitActionsToggle)(window, tx);
            }
        });
    let open = window.pr.menu_open;
    let trigger = kit
        .interactive(
            row().h(22.0).px(CHEVRON_PAD).center_y().child(
                icon(&CHEVRON_ICON, CHEVRON)
                    .color(c.icon_muted)
                    .a11y_hidden(),
            ),
        )
        .key(GIT_MENU_KEY)
        .role("button")
        .label("More git actions")
        .help("More git actions")
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .on_press(move |window: &mut Window| {
            if is_live {
                window.pr.menu_open = !window.pr.menu_open;
            }
        });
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
        .child(el().w(RULE).h(14.0).fill(c.border_base).a11y_hidden())
        .child(menu.build(kit, layer))
}
