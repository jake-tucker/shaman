//! What the browser's three panes share: the marks an issue's standing, its labels and its place are drawn as, what a
//! failure's guidance is said in, and the text of a moment.

use rune::{Color, El, Icon, LiveRegion, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::forge_guidance::Guidance;
use shaman_client_model::issues::plain;
use shaman_client_model::sidebar::words::compact_age;
use shaman_client_model::status::StatusRole;
use shaman_protocol::{
    IssueLabel, IssueState, IssueStateCategory, IssueUser, Outlook, SessionTimestamp,
};

use super::{IssuesAct, does};
use crate::theme;

pub(crate) static EXTERNAL_ICON: Icon = Icon {
    name: "shaman-external",
    view: 16.0,
    body: r#"<path d="M6.5 3.5H4a1.5 1.5 0 0 0-1.5 1.5v7A1.5 1.5 0 0 0 4 13.5h7a1.5 1.5 0 0 0 1.5-1.5V9.5M9.5 2.5h4v4M13.5 2.5l-6 6" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static REFRESH_ICON: Icon = Icon {
    name: "shaman-issues-refresh",
    view: 16.0,
    body: r#"<path d="M13 8a5 5 0 1 1-1.35-3.42M13 3.25v2.6h-2.6" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

pub(crate) static EDIT_ICON: Icon = Icon {
    name: "shaman-edit",
    view: 16.0,
    body: r#"<path d="M11.2 2.8a1.4 1.4 0 0 1 2 2l-7.2 7.2-2.7.7.7-2.7 7.2-7.2Z" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linejoin="round"/>"#,
};

pub(crate) static REMOVE_ICON: Icon = Icon {
    name: "shaman-remove",
    view: 16.0,
    body: r#"<path d="M3.5 4.5h9M6.5 4.5V3h3v1.5M4.75 4.5l.5 8.5h5.5l.5-8.5" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

pub(crate) static REACT_ICON: Icon = Icon {
    name: "shaman-react",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.75" fill="none" stroke="currentColor" stroke-width="1.25"/><path d="M5.5 9.25a2.9 2.9 0 0 0 5 0" fill="none" stroke="currentColor" stroke-width="1.25" stroke-linecap="round"/><circle cx="6" cy="6.5" r=".8" fill="currentColor"/><circle cx="10" cy="6.5" r=".8" fill="currentColor"/>"#,
};

/// What an issue open to no change here wears, beside what its tooltip says of it.
pub(crate) const READ_ONLY: &str = "Read-only";

/// The colour an issue's standing is marked in.
pub(crate) fn state_color(category: IssueStateCategory, kit: &Kit) -> Color {
    match category {
        IssueStateCategory::Open => theme::role(kit, StatusRole::Success),
        IssueStateCategory::Closed => kit.c.icon_muted,
        IssueStateCategory::Unknown => theme::role(kit, StatusRole::Info),
    }
}

/// A small disc of `color`, said by whatever words stand beside it.
pub(crate) fn dot(size: f32, color: Color) -> El {
    el().size(size, size)
        .radius(999.0)
        .fill(color)
        .a11y_hidden()
}

/// The state `state` is in, in words: "Closed as not planned" where why says more than its name.
pub(crate) fn state_words(state: &IssueState) -> String {
    let name = plain::one_line(&state.name);
    match state
        .close_reason
        .as_deref()
        .map(|reason| plain::one_line(reason).to_lowercase().replace('_', " "))
        .filter(|reason| !reason.is_empty() && *reason != name.to_lowercase())
    {
        Some(reason) => format!("{name} as {reason}"),
        None => name,
    }
}

/// A quiet pill: words in the kit's own ink, which every form reads well on the pill's fill, led by `lead`.
pub(crate) fn pill(lead: Option<El>, words: impl Into<String>, kit: &Kit) -> El {
    row()
        .px(7.0)
        .py(2.0)
        .gap(5.0)
        .center_y()
        .radius(999.0)
        .fill(kit.c.layer_02)
        .border(1.0, kit.c.border_base)
        .min_w(0.0)
        .children(lead)
        .child(
            text(words.into())
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        )
}

pub(crate) fn state_pill(state: &IssueState, kit: &Kit) -> El {
    pill(
        Some(dot(7.0, state_color(state.category, kit))),
        state_words(state),
        kit,
    )
}

/// The dot a label wears: in its tracker's colour, ringed so that one the colour of the page still shows.
pub(crate) fn label_dot(color: Option<&str>, kit: &Kit) -> El {
    dot(
        7.0,
        color.and_then(theme::label_dot).unwrap_or(kit.c.icon_muted),
    )
    .border(1.0, kit.c.border_strong)
}

pub(crate) fn label_pill(label: &IssueLabel, kit: &Kit) -> El {
    pill(
        Some(label_dot(label.color.as_deref(), kit)),
        plain::one_line(&label.name),
        kit,
    )
}

/// The Remote an issue is reached through, or nothing where that is this machine.
pub(crate) fn origin_pill(origin: &Outlook, kit: &Kit) -> Option<El> {
    origin
        .remote_name()
        .map(|remote| pill(None, plain::one_line(remote), kit))
}

/// `user` as a login is written, or what stands for an account since gone.
pub(crate) fn login(user: Option<&IssueUser>) -> String {
    user.map(|user| plain::one_line(&user.login))
        .filter(|login| !login.is_empty())
        .map_or_else(|| "someone".to_owned(), |login| format!("@{login}"))
}

/// How long ago `at` was, as the Sidebar's rows say it.
pub(crate) fn age(at: SessionTimestamp, now: SessionTimestamp) -> String {
    compact_age(at, now.0).to_string()
}

/// `words` small and quiet.
pub(crate) fn quiet(words: impl Into<String>, kit: &Kit) -> El {
    text(words.into())
        .font(kit.ty.small)
        .color(kit.c.text_muted)
}

/// Why something was not done, beneath what asked for it.
pub(crate) fn failure(words: &str, key: &str, kit: &Kit) -> El {
    said(StatusRole::Error, words, kit).key(key.to_owned())
}

/// `words` beside the mark of `role`: the ink is the kit's own, so they read as well in either form.
pub(crate) fn said(role: StatusRole, words: &str, kit: &Kit) -> El {
    let mark = match role {
        StatusRole::Info => &rune_kit::glyphs::INFO,
        StatusRole::Warning => &rune_kit::glyphs::WARNING,
        StatusRole::Error => kit.glyph.circle_x,
        StatusRole::Success => &rune_kit::glyphs::CIRCLE_CHECK,
    };
    row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(7.0)
        .role("status")
        .live_region(LiveRegion::Polite)
        .child(icon(mark, 14.0).color(theme::role(kit, role)).mt(1.0))
        .child(
            text(words.to_owned())
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

/// A strip saying `content` over what stands beneath it, in the tone of `role`.
pub(crate) fn strip(role: StatusRole, content: El, kit: &Kit) -> El {
    let tone = theme::role_tone(kit, role);
    row()
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(tone.bg)
        .border_sides([0.0, 0.0, 1.0, 0.0], tone.border)
        .child(content)
}

/// What `guidance` says and offers, keyed `key`: its sentence with whatever else puts it right, the cue that what is
/// shown was read before, and the act that puts it right here.
pub(crate) fn guidance(guidance: &Guidance, key: &str, kit: &Kit) -> El {
    let mut words = guidance.message.clone();
    if let Some(alternative) = &guidance.alternative {
        words.push(' ');
        words.push_str(alternative);
    }
    let mut line = strip(
        guidance.role,
        said(guidance.role, &words, kit).key(format!("{key}-words")),
        kit,
    )
    .key(key.to_owned());
    if let Some(cue) = guidance.cached_cue {
        line = line.child(pill(None, cue, kit).key(format!("{key}-cached")));
    }
    if let Some(action) = guidance.action {
        line = line.child(
            Button::new(action.label())
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .on_press(does(IssuesAct::Guidance(action)))
                .build(kit)
                .key(format!("{key}-act")),
        );
    }
    line
}

/// A quiet button of `mark` alone, called `label`, doing `act`.
pub(crate) fn icon_act(
    mark: &'static Icon,
    label: &'static str,
    key: impl Into<String>,
    act: IssuesAct,
    kit: &Kit,
) -> El {
    IconButton::new(mark)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .label(label)
        .help(label)
        .on_press(does(act))
        .build(kit)
        .key(key.into())
}

/// A button saying `label`, doing `act`.
pub(crate) fn act(
    label: impl Into<String>,
    variant: ButtonVariant,
    key: impl Into<String>,
    act: IssuesAct,
    kit: &Kit,
) -> El {
    Button::new(label)
        .variant(variant)
        .control_size(ControlSize::Small)
        .on_press(does(act))
        .build(kit)
        .key(key.into())
}
