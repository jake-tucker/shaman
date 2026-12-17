//! The reader, in the main view's place: what kept anything from being read, over the issue selected — how it stands,
//! what it says, what happened to it and what was said of it, and what is being written back.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner, TextArea, TextInput};
use shaman_client_model::issues::{
    InspectorItem, IssueAt, IssueChange, IssueReading, IssueStanding, IssuesFocus, READING_ISSUE,
    START_A_SESSION, TextField, ThreadItem, ThreadPlace, event_words, plain, reaction_glyph,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{
    IssueComment, IssueCommentAudience, IssueDetail, IssueEvent, IssueEventKind,
    IssueReactionGroup, IssueReactionKind,
};

use super::body::{Drawing, Said};
use super::{IssuesAct, body, does, parts, popovers};
use crate::chords::tooltip_with_chord;
use crate::theme::{self, Styles};
use crate::window::Window;

pub(crate) const READER_KEY: &str = "issues-reader";
pub(crate) const NOTICE_KEY: &str = "issues-notice";
pub(crate) const NOTICE_WORDS_KEY: &str = "issues-notice-words";
pub(crate) const DISMISS_KEY: &str = "issues-notice-dismiss";
pub(crate) const PLACE_KEY: &str = "issue-place";
pub(crate) const STATE_KEY: &str = "issue-state";
pub(crate) const READ_ONLY_KEY: &str = "issue-read-only";
pub(crate) const START_KEY: &str = "issue-start";
pub(crate) const EDIT_KEY: &str = "issue-edit";
pub(crate) const OPEN_KEY: &str = "issue-open";
pub(crate) const TITLE_KEY: &str = "issue-title";
pub(crate) const BODY_KEY: &str = "issue-body";
pub(crate) const EDIT_TITLE_KEY: &str = "issue-edit-title";
pub(crate) const EDIT_BODY_KEY: &str = "issue-edit-body";
pub(crate) const SAVE_EDIT_KEY: &str = "issue-edit-save";
pub(crate) const CANCEL_EDIT_KEY: &str = "issue-edit-cancel";
pub(crate) const DISCARD_EDIT_KEY: &str = "issue-edit-discard";
pub(crate) const KEEP_EDITING_KEY: &str = "issue-edit-keep";
pub(crate) const TIMELINE_KEY: &str = "issue-timeline";
pub(crate) const OLDER_KEY: &str = "issue-older";
pub(crate) const COMMENT_KEY: &str = "issue-comment";
pub(crate) const SEND_KEY: &str = "issue-comment-send";
pub(crate) const AUDIENCE_KEY: &str = "issue-comment-audience";
pub(crate) const KEPT_KEY: &str = "issue-kept";
pub(crate) const WITHHELD_KEY: &str = "issue-withheld";
pub(crate) const UNREAD_KEY: &str = "issue-unread";

/// The widest the issue's words run, and the room at either side of them, in points.
const COLUMN: f32 = 820.0;
const SIDES: f32 = 24.0;
/// What a card's border and padding take of that width.
const CARD: f32 = 2.0 * 14.0 + 2.0;

/// How tall a row of the thread is taken to be until it is measured, and the room beneath each, in points.
const ROW_ESTIMATE: f32 = 90.0;
const THREAD_GAP: f32 = 12.0;

/// Element key of what scrolls issue `at`.
pub(crate) fn scroll_key(at: &IssueAt) -> String {
    format!("issue-scroll-{}", super::inbox::row_key(at))
}

/// Element key of one of the strips over the reader.
pub(crate) fn banner_key(place: usize) -> String {
    format!("issues-banner-{place}")
}

/// Element key of what gives a reaction to the issue, or to its comment `comment`.
pub(crate) fn react_key(comment: Option<&str>) -> String {
    format!("issue-react-{}", comment.unwrap_or("issue"))
}

/// Element key of a reaction given to either.
pub(crate) fn reaction_key(comment: Option<&str>, kind: IssueReactionKind) -> String {
    format!("{}-{kind:?}", react_key(comment))
}

/// Element key of a comment, and of what it says.
pub(crate) fn comment_key(id: &str) -> String {
    format!("issue-comment-{id}")
}
pub(crate) fn comment_body_key(id: &str) -> String {
    format!("issue-comment-{id}-body")
}

/// Element key of the entry at `place` of `detail`'s thread.
fn thread_key(place: ThreadPlace, detail: &IssueDetail) -> String {
    match place {
        ThreadPlace::Comment(at) => detail
            .comments
            .get(at)
            .map_or_else(String::new, |comment| comment_key(&comment.id)),
        ThreadPlace::Event(at) => event_key(at),
    }
}

/// Element key of the thing that happened at `place` among all that has happened to the issue.
pub(crate) fn event_key(place: usize) -> String {
    format!("issue-event-{place}")
}

/// What a reaction is called.
pub(crate) const fn reaction_name(kind: IssueReactionKind) -> &'static str {
    match kind {
        IssueReactionKind::ThumbsUp => "Thumbs up",
        IssueReactionKind::ThumbsDown => "Thumbs down",
        IssueReactionKind::Laugh => "Laugh",
        IssueReactionKind::Hooray => "Hooray",
        IssueReactionKind::Confused => "Confused",
        IssueReactionKind::Heart => "Heart",
        IssueReactionKind::Rocket => "Rocket",
        IssueReactionKind::Eyes => "Eyes",
        IssueReactionKind::Unknown => "Another reaction",
    }
}

/// How wide a body stands in the main view as the window is now laid out.
fn column(window: &Window) -> f32 {
    let pane = |pane: &rune_kit::shell::PaneState| if pane.is_open() { pane.width() } else { 0.0 };
    let main = window.viewport[0] - pane(&window.panes.sidebar) - pane(&window.panes.aside);
    (main - 2.0 * SIDES).clamp(120.0, COLUMN)
}

/// The reader, what stands over it pushed into `layer`.
pub(crate) fn view(window: &Window, styles: &Styles, version: u64, layer: &mut Vec<El>) -> El {
    let kit = &styles.kit;
    let browser = window.browsed();
    let mut reader = col()
        .key(READER_KEY)
        .role("region")
        .label("Issue")
        .focusable(true)
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .fill(kit.c.bg_base)
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.issues_part_entered(IssuesFocus::Reader);
            }
        });
    for (place, banner) in browser.banners().iter().enumerate() {
        reader = reader.child(parts::guidance(&banner.guidance, &banner_key(place), kit));
    }
    if let Some(notice) = browser.notice() {
        reader = reader.child(
            parts::strip(
                notice.role,
                parts::said(notice.role, &notice.text, kit).key(NOTICE_WORDS_KEY),
                kit,
            )
            .key(NOTICE_KEY)
            .child(parts::icon_act(
                kit.glyph.close,
                "Dismiss",
                DISMISS_KEY,
                IssuesAct::DismissNotice,
                kit,
            )),
        );
    }
    let Some(reading) = browser.reading() else {
        // The inbox says what there is none of; here there is only nothing chosen.
        return reader.child(
            col()
                .w_full()
                .grow(1.0)
                .center()
                .child(parts::quiet("No issue selected", kit).key("issue-none")),
        );
    };
    if let Some(problem) = &reading.problem {
        reader = reader.child(parts::guidance(problem, "issue-problem", kit));
    }
    let drawing = Rc::new(Drawing {
        kit: kit.clone(),
        markdown: styles.markdown.clone(),
        syntax: styles.syntax,
        version,
        width: column(window) - CARD,
    });
    reader.child(head(window, &reading, kit)).child(
        col()
            // Another issue is read from its top.
            .key(scroll_key(&reading.at))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .items_center()
            .child(
                col()
                    .w_full()
                    .max_w(COLUMN + 2.0 * SIDES)
                    .min_w(0.0)
                    .px(SIDES)
                    .py(18.0)
                    .gap(16.0)
                    .child(issue(window, &reading, &drawing, layer)),
            ),
    )
}

/// The reader's head: what the issue is called and where, how it stands, and what is done with the whole of it.
fn head(window: &Window, reading: &IssueReading<'_>, kit: &Kit) -> El {
    let browser = window.browsed();
    let key = reading.summary.map_or_else(
        || plain::one_line(&reading.at.issue.key),
        |summary| summary.display_key.clone(),
    );
    let mut left = row()
        .gap(8.0)
        .center_y()
        .min_w(0.0)
        .grow(1.0)
        .shrink()
        .child(
            parts::quiet(
                format!("{} · {key}", plain::one_line(&reading.at.issue.scope)),
                kit,
            )
            .key(PLACE_KEY)
            .truncate()
            .min_w(0.0),
        );
    if let Some(summary) = reading.summary {
        left = left.child(parts::state_pill(&summary.state, kit).key(STATE_KEY));
    }
    left = left
        .children(parts::origin_pill(&reading.at.origin, kit).map(|pill| pill.key("issue-origin")));
    if let Some(badge) = reading.badge {
        left = left.child(
            parts::pill(
                Some(icon(kit.glyph.lock, 11.0).color(kit.c.icon_muted)),
                badge,
                kit,
            )
            .key(READ_ONLY_KEY),
        );
    }
    let mut acts = row().gap(4.0).center_y();
    if let Some(change) = reading.changing {
        acts = acts.child(
            row()
                .key("issue-changing")
                .role("status")
                .gap(6.0)
                .center_y()
                .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
                .child(parts::quiet(change.doing(), kit)),
        );
    }
    // With the Aside gone, what it heads with is here.
    if !window.panes.aside.is_open() {
        acts = acts.child(parts::act(
            START_A_SESSION,
            ButtonVariant::Contrast,
            START_KEY,
            IssuesAct::Inspect(InspectorItem::Start),
            kit,
        ));
    }
    if browser.withheld(&IssueChange::Edit).is_none() && browser.edit_written().is_none() {
        acts = acts.child(parts::icon_act(
            &parts::EDIT_ICON,
            "Edit issue",
            EDIT_KEY,
            IssuesAct::Edit,
            kit,
        ));
    }
    if reading
        .summary
        .is_some_and(|summary| !summary.url.is_empty())
    {
        acts = acts.child(parts::icon_act(
            &parts::EXTERNAL_ICON,
            "Open on GitHub",
            OPEN_KEY,
            IssuesAct::OpenOnTracker,
            kit,
        ));
    }
    row()
        .w_full()
        .min_w(0.0)
        .h(40.0)
        .px(SIDES)
        .gap(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], kit.c.border_muted)
        .child(left)
        .child(acts)
}

fn issue(
    window: &Window,
    reading: &IssueReading<'_>,
    drawing: &Rc<Drawing>,
    layer: &mut Vec<El>,
) -> El {
    let kit = &drawing.kit;
    let browser = window.browsed();
    let mut page = col().w_full().min_w(0.0).gap(16.0);
    let edit = browser.edit_written();
    if let Some(edit) = edit {
        page = page.child(editing(window, edit, kit));
    } else if let Some(summary) = reading.summary {
        page = page.child(
            col()
                .key("issue-heading")
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .child(
                    text(summary.title.clone())
                        .key(TITLE_KEY)
                        .role("heading")
                        .level(1)
                        .font(TextStyle {
                            size: 19.0,
                            line_height: 26.0,
                            ..kit.ty.ui_medium
                        })
                        .color(kit.c.text_base)
                        .selectable(true)
                        .wrap()
                        .min_w(0.0),
                )
                .child(
                    parts::quiet(
                        format!(
                            "Opened by {} {} ago · updated {} ago · {}",
                            parts::login(summary.author.as_ref()),
                            parts::age(summary.created_at, browser.now()),
                            parts::age(summary.updated_at, browser.now()),
                            counted(summary.comment_count, "comment"),
                        ),
                        kit,
                    )
                    .key("issue-facts")
                    .wrap()
                    .min_w(0.0),
                ),
        );
    }
    let Some(detail) = reading.detail else {
        return match reading.standing {
            IssueStanding::Unread => page.child(
                col()
                    .key(UNREAD_KEY)
                    .gap(10.0)
                    .items_start()
                    .child(parts::quiet("This issue couldn't be read", kit))
                    .child(parts::act(
                        "Try again",
                        ButtonVariant::Outline,
                        "issue-retry",
                        IssuesAct::Refresh,
                        kit,
                    )),
            ),
            IssueStanding::Reading | IssueStanding::Whole => page.child(
                row()
                    .key("issue-reading")
                    .role("status")
                    .gap(8.0)
                    .center_y()
                    .child(Spinner::new().size(13.0).color(kit.c.icon_muted).build(kit))
                    .child(parts::quiet(READING_ISSUE, kit)),
            ),
        };
    };
    let may_react = browser.withheld(&IssueChange::Reaction(None)).is_none();
    if edit.is_none() {
        let mut said = card(kit).key("issue-said");
        said = if detail.body.trim().is_empty() {
            said.child(parts::quiet("No description", kit).key(BODY_KEY))
        } else {
            said.child(body::view(
                window,
                &reading.at,
                &Said::Issue,
                &detail.body,
                BODY_KEY,
                drawing,
            ))
        };
        page = page.child(said.children(reactions(None, &detail.reactions, may_react, kit)));
    }
    popovers::reactions(window, kit, layer);
    page.child(activity(
        window,
        reading,
        detail,
        drawing.clone(),
        may_react,
    ))
    .child(composer(window, kit))
}

/// "1 comment", "12 comments".
fn counted(count: u64, what: &str) -> String {
    if count == 1 {
        format!("1 {what}")
    } else {
        format!("{count} {what}s")
    }
}

fn card(kit: &Kit) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .padding(14.0)
        .radius(kit.radius.lg)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_muted)
}

/// The reactions `given` to the issue or to its comment `comment`, each pressed to give it or take it back, then what
/// gives another; nothing where there are none and none may be given.
fn reactions(
    comment: Option<&str>,
    given: &[IssueReactionGroup],
    may: bool,
    kit: &Kit,
) -> Option<El> {
    let shown = given
        .iter()
        .filter(|group| group.count > 0 && reaction_glyph(group.kind).is_some())
        .collect::<Vec<_>>();
    if shown.is_empty() && !may {
        return None;
    }
    let mut line = row().w_full().min_w(0.0).gap(5.0).wrap().center_y();
    for group in shown {
        let pill = row()
            .key(reaction_key(comment, group.kind))
            .h(24.0)
            .px(8.0)
            .gap(5.0)
            .center_y()
            .radius(999.0)
            .border(
                1.0,
                if group.viewer_reacted {
                    kit.c.border_strong
                } else {
                    kit.c.border_base
                },
            )
            .fill(if group.viewer_reacted {
                kit.c.layer_03
            } else {
                kit.c.layer_01
            })
            .child(
                text(reaction_glyph(group.kind).unwrap_or_default())
                    .font(kit.ty.small)
                    .color(kit.c.text_base),
            )
            .child(
                text(group.count.to_string())
                    .font(kit.ty.small)
                    .color(kit.c.text_base),
            );
        let label = format!("{}, {}", reaction_name(group.kind), group.count);
        line = line.child(if may {
            kit.interactive(pill)
                .role("button")
                .focusable(true)
                .label(label)
                .checked(group.viewer_reacted)
                .on_press(does(IssuesAct::React(
                    comment.map(str::to_owned),
                    group.kind,
                )))
        } else {
            pill.role("image").label(label)
        });
    }
    if may {
        line = line.child(popovers::reactions_trigger(
            comment,
            parts::icon_act(
                &parts::REACT_ICON,
                "Add a reaction",
                react_key(comment),
                IssuesAct::Reactions(comment.map(str::to_owned)),
                kit,
            ),
            kit,
        ));
    }
    Some(line)
}

/// What was said of the issue and what happened to it, in order, the older read as they are asked for: only the rows
/// in and near view are built, however long the thread.
fn activity(
    window: &Window,
    reading: &IssueReading<'_>,
    detail: &IssueDetail,
    drawing: Rc<Drawing>,
    may_react: bool,
) -> El {
    let kit = &drawing.kit;
    let browser = window.browsed();
    let mut thread = col().key("issue-activity").w_full().min_w(0.0).gap(12.0);
    let mut head = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text("Activity")
                .role("heading")
                .level(2)
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base),
        )
        .child(row().grow(1.0));
    if !detail.timeline.is_empty() {
        head = head.child(parts::act(
            if browser.shows_timeline() {
                "Hide events"
            } else {
                "Show events"
            },
            ButtonVariant::Ghost,
            TIMELINE_KEY,
            IssuesAct::Timeline,
            kit,
        ));
    }
    thread = thread.child(head);
    if detail.comments_cursor.is_some() {
        let left = detail
            .summary
            .comment_count
            .saturating_sub(detail.comments.len() as u64);
        let words = if reading.reading_older {
            "Reading older comments…".to_owned()
        } else if left > 0 {
            format!("Load {}", counted(left, "older comment"))
        } else {
            "Load older comments".to_owned()
        };
        thread = thread.child(
            Button::new(words)
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .disabled(reading.reading_older)
                .on_press(does(IssuesAct::LoadOlder))
                .build(kit)
                .key(OLDER_KEY),
        );
    }
    if let Some(problem) = &reading.older_problem {
        thread = thread.child(parts::failure(problem, "issue-older-failed", kit));
    }
    let places = browser.thread_places(detail);
    if places.is_empty() {
        return thread.child(parts::quiet("No comments yet", kit).key("issue-no-comments"));
    }
    // Each by what it is and not by its row, which older comments read in above it move.
    let keys = places
        .iter()
        .map(|place| thread_key(*place, detail))
        .collect::<Rc<[String]>>();
    let places: Rc<[ThreadPlace]> = places.into();
    let at = reading.at.clone();
    let count = keys.len();
    let keyed = keys.clone();
    thread.child(
        col()
            .key("issue-thread")
            .w_full()
            .min_w(0.0)
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                ROW_ESTIMATE,
                move |_: &Window, row| Cow::Owned(keyed[row].clone()),
                move |window: &Window, row| {
                    let browser = window.browsed();
                    let item = browser
                        .detail_of(&at)
                        .and_then(|detail| places[row].of(detail));
                    // The rows stand apart by what each holds beneath it.
                    let held = col().w_full().min_w(0.0).pb(THREAD_GAP);
                    match item {
                        Some(ThreadItem::Comment(said)) => {
                            held.child(comment(window, &at, said, &drawing, may_react))
                        }
                        Some(ThreadItem::Event(event)) => {
                            held.child(happened(window, event, keys[row].clone(), &drawing.kit))
                        }
                        None => el(),
                    }
                },
            )
            .on_visible_rows(|window: &mut Window, rows| window.issue_rows_seen(rows)),
    )
}

fn comment(
    window: &Window,
    at: &IssueAt,
    said: &IssueComment,
    drawing: &Drawing,
    may_react: bool,
) -> El {
    let kit = &drawing.kit;
    let now = window.browsed().now();
    let mut by = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(
            text(parts::login(said.author.as_ref()))
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .child(parts::quiet(
            format!(
                "{} ago{}",
                parts::age(said.created_at, now),
                if said.updated_at.is_some_and(|at| at > said.created_at) {
                    " · edited"
                } else {
                    ""
                }
            ),
            kit,
        ));
    if said.internal {
        by = by.child(parts::pill(None, "Internal", kit));
    }
    card(kit)
        .key(comment_key(&said.id))
        .role("article")
        .label(format!("Comment by {}", parts::login(said.author.as_ref())))
        .child(by)
        .child(body::view(
            window,
            at,
            &Said::Comment(said.id.clone()),
            &said.body,
            &comment_body_key(&said.id),
            drawing,
        ))
        .children(reactions(Some(&said.id), &said.reactions, may_react, kit))
}

/// One thing that happened to the issue, in a line.
fn happened(window: &Window, event: &IssueEvent, key: String, kit: &Kit) -> El {
    let mark = match event.kind {
        IssueEventKind::Reopened => theme::role(kit, StatusRole::Success),
        IssueEventKind::StateChanged | IssueEventKind::Referenced => {
            theme::role(kit, StatusRole::Info)
        }
        _ => kit.c.icon_muted,
    };
    let words = text(format!(
        "{} {}",
        parts::login(event.actor.as_ref()),
        event_words(event)
    ))
    .font(kit.ty.small)
    .color(kit.c.text_muted)
    .wrap()
    .min_w(0.0);
    let words = match event
        .source_url
        .as_deref()
        .and_then(plain::web_url)
        .map(str::to_owned)
    {
        Some(url) => kit
            .interactive(row().radius(kit.radius.sm).min_w(0.0).shrink().child(words))
            .role("link")
            .focusable(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.services.links.open(tx, &url);
            }),
        None => row().min_w(0.0).shrink().child(words),
    };
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .px(14.0)
        .child(parts::dot(6.0, mark).mt(5.0))
        .child(words)
        .child(parts::quiet(
            format!("{} ago", parts::age(event.at, window.browsed().now())),
            kit,
        ))
}

/// The issue's title and body as they are being edited, in the place of both.
fn editing(window: &Window, edit: &shaman_client_model::issues::EditSheet, kit: &Kit) -> El {
    let browser = window.browsed();
    // One kept from before the issue could no longer be changed is there to be copied.
    let sendable = browser.withheld(&IssueChange::Edit).is_none();
    let held = edit.is_saving() || !sendable;
    let mut form = card(kit)
        .key("issue-edit-form")
        .role("form")
        .label("Edit issue")
        .child(
            TextInput::new(&window.issues.fields.edit_title)
                .label("Title")
                .placeholder("Title")
                .width(None)
                .read_only(held)
                .on_edit(|window: &mut Window| &mut window.issues.fields.edit_title)
                .on_change(|window: &mut Window, _| window.issue_field_edited(TextField::EditTitle))
                .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                    if ev.key == Key::Enter && crate::composer::bare(ev.mods) {
                        tx.focus(EDIT_BODY_KEY, false);
                        return true;
                    }
                    sent_by(window, ev, IssuesAct::SaveEdit, tx)
                })
                .build(kit)
                .key(EDIT_TITLE_KEY),
        );
    form = match &edit.body_withheld {
        Some(why) => form.child(parts::said(StatusRole::Info, why, kit)),
        None => form.child(
            TextArea::new(&window.issues.fields.edit_body)
                .label("Description")
                .placeholder("Description (Markdown)")
                .width(None)
                .auto_grow(6, 24)
                .return_inserts_newline(true)
                .read_only(held)
                .on_edit(|window: &mut Window| &mut window.issues.fields.edit_body)
                .on_change(|window: &mut Window, _| window.issue_field_edited(TextField::EditBody))
                .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                    sent_by(window, ev, IssuesAct::SaveEdit, tx)
                })
                .build(kit)
                .key(EDIT_BODY_KEY),
        ),
    };
    if edit.is_discarding() {
        return form
            .child(parts::said(
                StatusRole::Warning,
                "What you typed isn't saved. Discard it?",
                kit,
            ))
            .child(
                row()
                    .gap(6.0)
                    .child(parts::act(
                        "Discard",
                        ButtonVariant::Outline,
                        DISCARD_EDIT_KEY,
                        IssuesAct::DiscardEdit,
                        kit,
                    ))
                    .child(parts::act(
                        "Keep editing",
                        ButtonVariant::Ghost,
                        KEEP_EDITING_KEY,
                        IssuesAct::KeepEditing,
                        kit,
                    )),
            );
    }
    if let Some(why) = &edit.failure {
        form = form.child(parts::failure(why, "issue-edit-failed", kit));
    }
    let mut acts = row().gap(6.0).center_y();
    if sendable {
        acts = acts.child(sending(
            window,
            if edit.is_saving() {
                "Saving…"
            } else {
                "Save"
            },
            SAVE_EDIT_KEY,
            edit.is_saving(),
            IssuesAct::SaveEdit,
            kit,
        ));
    }
    form.child(acts.child(parts::act(
        "Cancel",
        ButtonVariant::Ghost,
        CANCEL_EDIT_KEY,
        if sendable {
            IssuesAct::CancelEdit
        } else {
            IssuesAct::DiscardEdit
        },
        kit,
    )))
}

/// Does `act` where `ev` is the chord that sends.
fn sent_by(window: &mut Window, ev: &KeyEvent, act: IssuesAct, tx: &mut Tx) -> bool {
    let sends = popovers::sends(window, ev);
    if sends {
        window.run_issues(act, tx);
    }
    sends
}

/// The button sending what is written, its chord in its tooltip.
fn sending(
    window: &Window,
    label: &'static str,
    key: &'static str,
    busy: bool,
    act: IssuesAct,
    kit: &Kit,
) -> El {
    let chord = if window.platform == crate::platform::Platform::Mac {
        "⌘↩"
    } else {
        "Ctrl+Enter"
    };
    Button::new(label)
        .variant(ButtonVariant::Contrast)
        .control_size(ControlSize::Small)
        .disabled(busy)
        .help(tooltip_with_chord(label, chord))
        .on_press(does(act))
        .build(kit)
        .key(key)
}

/// What is written back to the issue, at the thread's foot: the comment's field, or why there is none.
fn composer(window: &Window, kit: &Kit) -> El {
    let browser = window.browsed();
    let written = browser.comment_written();
    if let Some(why) = browser.withheld(&IssueChange::Comment) {
        let mut foot = col()
            .key("issue-foot")
            .w_full()
            .min_w(0.0)
            .gap(10.0)
            .child(parts::said(StatusRole::Info, &why, kit).key(WITHHELD_KEY));
        // What was written before it could no longer be sent is still its writer's, to copy.
        if let Some(sheet) = written.filter(|sheet| !sheet.draft.trim().is_empty()) {
            foot = foot.child(
                card(kit)
                    .key(KEPT_KEY)
                    .role("group")
                    .label("Your comment, which wasn't sent")
                    .child(parts::quiet(
                        "Your comment wasn't sent. Select it to copy it",
                        kit,
                    ))
                    .child(
                        text(sheet.draft.clone())
                            .font(kit.ty.body)
                            .color(kit.c.text_base)
                            .selectable(true)
                            .wrap()
                            .min_w(0.0),
                    ),
            );
        }
        return foot;
    }
    let saving = written.is_some_and(|sheet| sheet.is_saving());
    let mut foot = card(kit).key("issue-foot").gap(8.0).child(
        TextArea::new(&window.issues.fields.comment)
            .label("Comment")
            .placeholder("Add a comment (Markdown)…")
            .width(None)
            .auto_grow(3, 14)
            .return_inserts_newline(true)
            .read_only(saving)
            .on_edit(|window: &mut Window| &mut window.issues.fields.comment)
            .on_change(|window: &mut Window, _| window.issue_field_edited(TextField::Comment))
            .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
                sent_by(window, ev, IssuesAct::SendComment, tx)
            })
            .build(kit)
            .key(COMMENT_KEY),
    );
    if let Some(why) = written.and_then(|sheet| sheet.failure.as_deref()) {
        foot = foot.child(parts::failure(why, "issue-comment-failed", kit));
    }
    let mut acts = row().w_full().gap(6.0).center_y().child(row().grow(1.0));
    if let Some(audience) = written.and_then(|sheet| sheet.audience) {
        acts = acts.child(parts::act(
            match audience {
                IssueCommentAudience::Public => "Seen by the customer",
                IssueCommentAudience::Internal | IssueCommentAudience::Unknown => {
                    "Seen by the team alone"
                }
            },
            ButtonVariant::Ghost,
            AUDIENCE_KEY,
            IssuesAct::Audience,
            kit,
        ));
    }
    foot.child(acts.child(sending(
        window,
        if saving { "Adding…" } else { "Comment" },
        SEND_KEY,
        saving,
        IssuesAct::SendComment,
        kit,
    )))
}
