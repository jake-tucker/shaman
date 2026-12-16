//! What every place a pull request is drawn shares: its mark and its ink, how its checks stand, that it is watched,
//! and the small controls the popover and the dialogs are made of.

use rune::{El, Icon, TextStyle, Tx, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Loader};
use shaman_client_model::forge_guidance::Guidance;
use shaman_client_model::pull_request_work::{PullRequestLook, WorkNotice, until_word};
use shaman_client_model::status::StatusRole;
use shaman_protocol::PullRequestWatchUntil;

use super::{WorkAct, does};
use crate::issues::parts as said;
use crate::theme::{self, PullRequestInks};
use crate::window::Window;

pub(crate) static PR_ICON: Icon = Icon {
    name: "shaman-pr",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M8.5 3.75h1.5a1.5 1.5 0 0 1 1.5 1.5v5.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

static PR_MERGED_ICON: Icon = Icon {
    name: "shaman-pr-merged",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="10.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M4.5 5.5c0 2.75 2 4.75 5.5 4.75" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

static PR_DRAFT_ICON: Icon = Icon {
    name: "shaman-pr-draft",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M11.5 4v1.2M11.5 7.2v1.2" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

static PR_CLOSED_ICON: Icon = Icon {
    name: "shaman-pr-closed",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M11.5 7.5v3.2M10 2.5l3 3M13 2.5l-3 3" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

/// A pull request is watched.
pub(crate) static WATCHED_ICON: Icon = Icon {
    name: "shaman-watched",
    view: 16.0,
    body: r#"<path d="M1.75 8s2.25-4 6.25-4 6.25 4 6.25 4-2.25 4-6.25 4-6.25-4-6.25-4Z" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/><circle cx="8" cy="8" r="1.75" fill="none" stroke="currentColor" stroke-width="1.25"/>"#,
};

pub(crate) static COMMIT_ICON: Icon = Icon {
    name: "shaman-commit",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="2.25" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M1.75 8h4M10.25 8h4" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static PUSH_ICON: Icon = Icon {
    name: "shaman-push",
    view: 16.0,
    body: r#"<path d="M8 12.25V3.75M4.75 6.75L8 3.5l3.25 3.25M3 13.25h10" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static LINK_ICON: Icon = Icon {
    name: "shaman-link",
    view: 16.0,
    body: r#"<path d="M6.75 9.25l2.5-2.5M5.5 6.5L4.25 7.75a2.12 2.12 0 1 0 3 3L8.5 9.5M10.5 9.5l1.25-1.25a2.12 2.12 0 1 0-3-3L7.5 6.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static BRANCH_ICON: Icon = Icon {
    name: "shaman-branch",
    view: 16.0,
    body: r#"<circle cx="4.5" cy="3.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="4.5" cy="12.25" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="11.5" cy="5.75" r="1.5" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M4.5 5.25v5.5M11.5 7.25c0 2.5-2.5 3.5-7 3.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/>"#,
};

pub(crate) static CHEVRON_ICON: Icon = Icon {
    name: "shaman-chevron-down",
    view: 16.0,
    body: r#"<path d="M4.5 6.25L8 9.75l3.5-3.5" fill="none" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// What turns the window itself to something: nothing is opened outside it.
pub(crate) static TURN_TO_ICON: Icon = Icon {
    name: "shaman-turn-to",
    view: 16.0,
    body: r#"<path d="M3 8h9.5M8.75 4.25L12.5 8l-3.75 3.75" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The mark of a pull request standing as `look` says.
pub(crate) const fn look_icon(look: PullRequestLook) -> &'static Icon {
    match look {
        PullRequestLook::Open | PullRequestLook::Unknown => &PR_ICON,
        PullRequestLook::Draft => &PR_DRAFT_ICON,
        PullRequestLook::Merged => &PR_MERGED_ICON,
        PullRequestLook::Closed => &PR_CLOSED_ICON,
    }
}

/// How wide [`checks_mark`] stands: what turns is drawn a little larger than a dot, to be seen to.
pub(crate) fn checks_width((_, role): (&'static str, StatusRole), size: f32) -> f32 {
    if role == StatusRole::Warning {
        size + 4.0
    } else {
        size
    }
}

/// How checks stand, `size` points across: an arc turning while any runs, and otherwise a dot. It is called by its words.
pub(crate) fn checks_mark(checks: (&'static str, StatusRole), size: f32, kit: &Kit) -> El {
    let (words, role) = checks;
    let color = theme::mark(kit, role);
    let across = checks_width(checks, size);
    let mark = match role {
        StatusRole::Warning => Loader::new().size(across).color(color).build(kit),
        _ => el().size(across, across).radius(across / 2.0).fill(color),
    };
    row()
        .center()
        .role("img")
        .label(words)
        .help(words)
        .child(mark.a11y_hidden())
}

/// That a pull request is watched until `until` says, and whether that holds its Session monitoring: in the colour of
/// news where it does, and quiet otherwise.
pub(crate) fn watch_mark(until: PullRequestWatchUntil, holding: bool, size: f32, kit: &Kit) -> El {
    let words = watch_words(until, holding);
    icon(&WATCHED_ICON, size)
        .color(if holding {
            theme::role(kit, StatusRole::Info)
        } else {
            kit.c.icon_muted
        })
        .role("img")
        .label(words.clone())
        .help(words)
}

/// What [`watch_mark`] is called.
fn watch_words(until: PullRequestWatchUntil, holding: bool) -> String {
    format!(
        "Watching until {}, {}",
        until_word(until),
        if holding { "holding" } else { "quiet" }
    )
}

/// How a pull request stands, in a word on a tint of its own ink.
pub(crate) fn look_pill(look: PullRequestLook, inks: &PullRequestInks, kit: &Kit) -> El {
    let ink = inks.look(look);
    row()
        .px(7.0)
        .py(1.5)
        .gap(4.0)
        .center_y()
        .radius(999.0)
        .fill(ink.alpha(PullRequestInks::TINT))
        .border(1.0, ink.alpha(0.28))
        .child(icon(look_icon(look), 11.0).color(ink).a11y_hidden())
        .child(text(look.word()).font(kit.ty.small_medium).color(ink))
}

/// How wide `words` stand on one line, before anything is laid out.
pub(crate) fn width(words: &str, style: TextStyle) -> f32 {
    rune::text::measure(words, &[], style, None).0.ceil()
}

/// How many characters of a branch are always left to tell it by.
const BRANCH_CHARS: usize = 8;

/// The least room `branch` is told by: all of it, or its first few characters where it is longer.
pub(crate) fn least_branch(branch: &str, style: TextStyle) -> f32 {
    if branch.chars().count() <= BRANCH_CHARS {
        return width(branch, style);
    }
    let kept = branch.chars().take(BRANCH_CHARS).collect::<String>();
    width(&format!("{kept}…"), style)
}

/// What parts one fact of a line from the next.
pub(crate) fn dot(kit: &Kit) -> El {
    text("·")
        .font(kit.ty.small)
        .color(kit.c.text_faint)
        .a11y_hidden()
}

/// A small heading over the part of a dialog it names.
pub(crate) fn heading(words: &'static str, kit: &Kit) -> El {
    text(words)
        .role("heading")
        .level(2)
        .font(kit.ty.small_medium)
        .color(kit.c.text_muted)
}

/// What the last act came to, as a screen reader is told it too.
pub(crate) fn notice(notice: &WorkNotice, key: &'static str, kit: &Kit) -> El {
    said::said(notice.role, &notice.text, kit).key(key)
}

/// Why something was not done, with the act that puts it right where there is one.
pub(crate) fn problem(problem: &Guidance, key: &'static str, kit: &Kit) -> El {
    let mut words = problem.message.clone();
    if let Some(alternative) = &problem.alternative {
        words.push(' ');
        words.push_str(alternative);
    }
    let mut line = row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(said::said(problem.role, &words, kit).key(format!("{key}-words")));
    if let Some(action) = problem.action {
        line = line.child(act(
            action.label(),
            ButtonVariant::Outline,
            format!("{key}-act"),
            WorkAct::Guidance(action),
            kit,
        ));
    }
    line
}

/// `words` in a box of their own, in the tone of `role`: what stands in the way of a git action, or stopped one.
pub(crate) fn boxed(role: StatusRole, words: &str, key: &'static str, kit: &Kit) -> El {
    let tone = theme::role_tone(kit, role);
    row()
        .w_full()
        .min_w(0.0)
        .px(10.0)
        .py(8.0)
        .radius(kit.radius.md)
        .fill(tone.bg)
        .border(1.0, tone.border)
        .child(said::said(role, words, kit).key(key))
}

/// What a screen reader is told of a pull request marked in a row or the band, in the words its marks are called by.
pub(crate) fn pull_request_words(
    number: u64,
    look: PullRequestLook,
    checks: Option<(&'static str, StatusRole)>,
    watch: Option<(PullRequestWatchUntil, bool)>,
) -> String {
    let mut said = vec![
        format!("Pull request #{number}"),
        look.word().to_lowercase(),
    ];
    said.extend(checks.map(|(words, _)| words.to_owned()));
    said.extend(watch.map(|(until, holding)| watch_words(until, holding).to_lowercase()));
    said.join(", ")
}

/// `words` beginning with a capital, every line of them drawn safely.
pub(crate) fn sentence(words: &str) -> String {
    let plain = shaman_client_model::issues::plain::prose(words.trim());
    let mut letters = plain.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// One of several things of which one is chosen.
pub(crate) fn choice(
    words: impl Into<String>,
    chosen: bool,
    key: impl Into<String>,
    act: WorkAct,
    kit: &Kit,
) -> El {
    let words = words.into();
    let c = &kit.c;
    let chip = row()
        .key(key.into())
        .px(8.0)
        .py(4.0)
        .center_y()
        .radius(kit.radius.sm)
        .border(
            1.0,
            if chosen {
                c.border_strong
            } else {
                c.border_muted
            },
        )
        .child(
            text(words.clone())
                .font(if chosen {
                    kit.ty.small_medium
                } else {
                    kit.ty.small
                })
                .color(if chosen { c.text_base } else { c.text_muted }),
        );
    let chip = if chosen {
        chip.fill(c.layer_02)
    } else {
        kit.interactive(chip)
    };
    chip.role("radio")
        .label(words)
        .checked(chosen)
        .focusable(true)
        .on_press(does(act))
}

/// A button saying `label`, doing `act`.
pub(crate) fn act(
    label: impl Into<String>,
    variant: ButtonVariant,
    key: impl Into<String>,
    act: WorkAct,
    kit: &Kit,
) -> El {
    Button::new(label)
        .variant(variant)
        .control_size(ControlSize::Small)
        .on_press(does(act))
        .build(kit)
        .key(key.into())
}

/// A quiet button of `mark` alone, called `label`, with `help` beside the pointer.
pub(crate) fn icon_act(
    mark: &'static Icon,
    label: String,
    help: &'static str,
    key: String,
    act: WorkAct,
    kit: &Kit,
) -> El {
    IconButton::new(mark)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(label)
        .on_press(does(act))
        .build(kit)
        .help(help)
        .key(key)
}

/// A dialog of the work's, over a scrim: its title line, what it holds, and the foot that is always in view.
pub(crate) struct Sheet {
    pub(crate) prefix: &'static str,
    pub(crate) title: &'static str,
    pub(crate) mark: &'static Icon,
    /// What follows the title, quieter.
    pub(crate) about: Option<String>,
    pub(crate) width: f32,
    /// The room there is, the window's height.
    pub(crate) window: f32,
    pub(crate) body: El,
    pub(crate) foot: El,
    pub(crate) on_key: fn(&mut Window, &rune::KeyEvent, &mut Tx) -> bool,
    /// Whether a press outside it shuts it.
    pub(crate) shut_outside: bool,
}

/// How far a dialog stands from the window's edges.
pub(crate) const MARGIN: f32 = 16.0;

impl Sheet {
    pub(crate) fn draw(self, kit: &Kit, layer: &mut Vec<El>) {
        let c = &kit.c;
        let prefix = self.prefix;
        let head = row()
            .key(format!("{prefix}-head"))
            .w_full()
            .px(16.0)
            .py(11.0)
            .gap(8.0)
            .center_y()
            .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
            .child(icon(self.mark, 15.0).color(c.icon_base).a11y_hidden())
            .child(
                text(self.title)
                    .key(format!("{prefix}-title"))
                    .role("heading")
                    .level(1)
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(row().grow(1.0).min_w(0.0).children(self.about.map(|about| {
                text(about)
                    .key(format!("{prefix}-about"))
                    .font(kit.ty.small)
                    .color(c.text_muted)
                    .truncate()
                    .min_w(0.0)
            })))
            .child(icon_act(
                kit.glyph.close,
                format!("Close {}", self.title.to_lowercase()),
                "Close",
                format!("{prefix}-close"),
                WorkAct::Close,
                kit,
            ));
        let panel = rune::col()
            .key(format!("{prefix}-dialog"))
            .role("dialog")
            .label(self.title)
            .w_full()
            .max_w(self.width)
            .max_h((self.window - 2.0 * MARGIN).max(0.0))
            .min_h(0.0)
            .radius(12.0)
            .clip_rounded(12.0)
            .fill(c.layer_01)
            .border(1.0, c.border_base)
            .child(head)
            .child(
                rune::col()
                    .key(format!("{prefix}-body"))
                    .w_full()
                    .shrink()
                    .min_h(0.0)
                    .scroll(rune::ScrollSpec::default())
                    .child(self.body),
            )
            .child(self.foot);
        let panel = kit
            .elevate(panel, &kit.elevation.overlay)
            .modal_tx(true, |window: &mut Window, tx: &mut Tx| {
                window.run_work(WorkAct::Close, tx);
            })
            .modal_click_outside(self.shut_outside)
            .on_key_preview(self.on_key);
        layer.push(
            el().key(format!("{prefix}-scrim"))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(c.scrim)
                .a11y_hidden(),
        );
        layer.push(
            rune::col()
                .key(format!("{prefix}-layer"))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .padding(MARGIN)
                .center()
                .child(panel),
        );
    }
}
