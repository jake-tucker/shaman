//! The Session the main view has open: its Transcript and the composer beneath, under the band that heads it with
//! its Title (`src/band.rs`), or what stands in its place while it is on its way open or failed to open.
//!
//! The Transcript is the TUI's, opened in place, in the Session Content Column at the prototype's cap: no wider than
//! [`COLUMN`], whatever `session.contentWidth` says, which is the TUI's alone. It is `virtual_rows` on a growth stack
//! inside a `stick_bottom` scroll, keyed and revised as the rows the model keeps say
//! ([`shaman_client_model::transcript::TranscriptRows`]): only the rows in view are built, a `memo` around each keeps
//! the ones whose revision has not moved, and the list rereads its keys only as their version moves. Which entries
//! are seen, which share a unit and how far each stands open are the model's, under the Transcript Settings both
//! Clients read (the fold posture, Groups, and whether Reasoning and Tool Calls are shown); how each is drawn is here.
//!
//! - **A Message is one row**, its Markdown whole, and one streaming grows under Rune's fast feather edge
//!   (`FAST_FEATHER`). The reader's Prompt is a bubble at the right of the column.
//! - **A Turn Fold is one row**: its marker, and the work it opens onto, which the model keeps in the one row with it.
//!   It glides open and shut on a spring of its own ([`FOLD_GLIDE`]), its marker held where it stood on screen. A
//!   Turn still working has no fold, and its work stands unfolded.
//! - **A Group** opens in place onto its members; what a member opens onto is drawn by the next surface to come.
//!
//! One drag selects across Messages, every Message's own selection group being cleared, and copies as Rune copies it.
//! A secondary press offers "Copy" where there is a selection and "Copy link" on a link, and nothing else, in place of
//! Rune's own menu; a link opens in the system's browser. Both go through the app's OS services (`src/os.rs`).
//!
//! Each unit is drawn under its key, the model's spelling of it, and says to a screen reader in its name what its
//! colour and its icons carry; one that opens says whether it is open as its state.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    El, GrowthSpec, PointerPress, PopupItem, PopupMenu, ScrollSpec, Spring, Tx, col, el, icon,
    memo, row, text, text_input,
};
use rune_kit::{Button, ButtonVariant, Kit, Markdown, MarkdownStyle, Spinner};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{
    ClientEvent, CommandContext, CommandSubject, ReaderAct, SemanticSessionCommand,
};
use shaman_client_model::transcript::{
    CutShort, FoldStep, GroupableKind, KeysVersion, SettledTally, SettledTurn, TranscriptUnit,
    TurnMarker, WorkKind, WorkTally, humanized_duration, reasoning_header, reasoning_label,
    resolved_fold_step, running_member, spoken_duration,
};
use shaman_client_model::view::{PressedUnit, UnitPress};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, FileChange, MessageRole, MessageStatus, SessionReference,
    TurnId,
};

use crate::theme::Styles;
use crate::window::Window;

/// The widest the Session Content Column grows, in points: the prototype's cap, the composer's box no wider.
pub(crate) const COLUMN: f32 = 760.0;

/// The widest a Prompt's bubble grows, in points.
const BUBBLE: f32 = 520.0;

/// The spring a Turn Fold glides open and shut on, its own rather than the growth stack's.
pub(crate) const FOLD_GLIDE: Spring = Spring::new(0.16, 0.0);

/// A row's height before it is measured, in points.
const ROW_ESTIMATE: f32 = 64.0;

/// How far the column stands from the pane's sides, in points.
const INSET: f32 = 20.0;

/// How far a Group's member stands in from its Group's marker, in points.
const MEMBER_INDENT: f32 = 18.0;

/// The height of a marker's line, a Turn Fold's or a Group's, in points.
const MARKER_HEIGHT: f32 = 26.0;

/// What the pane says while no Session is open.
pub(crate) const CHOOSE: &str = "Choose a session to read it here";

/// What the composer says while it is empty.
pub(crate) const PLACEHOLDER: &str = "Write a prompt";

/// What the main view says once a Session has been on its way open for longer than its quiet time.
pub(crate) const LOADING: &str = "Loading";

/// What asks again for a Session that failed to open.
pub(crate) const TRY_AGAIN: &str = "Try again";

/// What the menu a secondary press opens offers, by its items' ids.
pub(crate) const COPY: (&str, &str) = ("copy", "Copy");
pub(crate) const COPY_LINK: (&str, &str) = ("copy-link", "Copy link");

/// The key of the text a Transcript's row keyed `row` says, its row's key being its unit's
/// ([`shaman_client_model::transcript::UnitKey`]'s spelling): a Message's Markdown, or a line's text.
pub(crate) fn text_key(row: &str) -> String {
    format!("{row}-text")
}

/// The key of the marker a unit keyed `unit` opens and shuts by: a Turn Fold's, or a Group's.
pub(crate) fn marker_key(unit: &str) -> String {
    format!("{unit}-marker")
}

/// The key of the scroll viewport a Session's Transcript is read in: one for each Session, so each opens at its foot.
pub(crate) fn viewport_key(session: &SessionReference) -> String {
    format!("transcript-{}", session.session_id)
}

/// A Session on its way open: the route it is on its way to, when the window first saw it so, and whether it has been
/// on its way for longer than its quiet time and says so.
#[derive(Debug)]
pub(crate) struct OnItsWay {
    route: SessionReference,
    since: Option<f64>,
    pub(crate) shown: bool,
}

impl OnItsWay {
    /// `route` on its way open past its quiet time, as a scene poses it.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn shown(route: SessionReference) -> OnItsWay {
        OnItsWay {
            route,
            since: None,
            shown: true,
        }
    }
}

/// Moves a Session on its way open past its quiet time once it has been on its way that long, on the clock Rune polls
/// with, and forgets it once it has arrived, failed or been left; true when that changed what the window draws.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let open = window.model.open();
    let on_its_way = open
        .route()
        .filter(|_| open.is_loading() && open.opening_error().is_none())
        .cloned();
    let Some(route) = on_its_way else {
        return window
            .on_its_way
            .take()
            .is_some_and(|forgotten| forgotten.shown);
    };
    if window.on_its_way.as_ref().map(|way| &way.route) != Some(&route) {
        window.on_its_way = Some(OnItsWay {
            route,
            since: None,
            shown: false,
        });
    }
    let quiet = window.timings.quiet_opening.as_secs_f64();
    let way = window.on_its_way.as_mut().expect("just set");
    if way.shown {
        return false;
    }
    let since = *way.since.get_or_insert(clock);
    let waited = clock - since;
    if waited >= quiet {
        way.shown = true;
        return true;
    }
    tx.wake_after(std::time::Duration::from_secs_f64(quiet - waited));
    false
}

/// What the Transcript is drawn in, held once for every row the list builds.
struct Drawing {
    kit: Kit,
    markdown: MarkdownStyle,
}

/// The pane: the open Session, what stands in its place while it is on its way or failed to open, or what to do while
/// none is open. `version` names the styles the rows are drawn in, so a row drawn in other colours is drawn again.
pub(crate) fn view(window: &Window, styles: &Styles, version: u64) -> El {
    let kit = &styles.kit;
    let pane = col()
        .key("session")
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        // A flex item is at least as wide as its content, and a paragraph's content is one long line.
        .min_w(0.0);
    let open = window.model.open();
    if open.route().is_none() {
        return pane.child(none_open(window, kit));
    }
    if let Some(error) = open.opening_error() {
        return pane.child(failed_to_open(error, kit));
    }
    // Its Title is the band's, which heads the main view.
    let (Some(reference), Some(_)) = (open.reference(), open.snapshot()) else {
        // On its way: blank for its quiet time, then saying so.
        if window.on_its_way.as_ref().is_some_and(|way| way.shown) {
            return pane.center().child(
                text(LOADING)
                    .key("opening-loading")
                    .font(kit.ty.body)
                    .color(kit.c.text_muted),
            );
        }
        return pane;
    };
    let drawing = Rc::new(Drawing {
        kit: kit.clone(),
        markdown: styles.markdown.clone(),
    });
    pane.child(transcript(window, reference, drawing, version))
        .child(composer(window, kit))
}

/// What the pane holds while no Session is open: the wordmark, the Channel where it is not the release one, and what
/// to do.
fn none_open(window: &Window, kit: &Kit) -> El {
    let mut none = col()
        .key("none-open")
        .w_full()
        .grow(1.0)
        .center()
        .gap(4.0)
        .child(
            text("Shaman")
                .key("wordmark")
                .font(kit.ty.body)
                .color(kit.c.text_faint),
        );
    // Any Channel but the release one is named wherever the window stands; the release one, the ordinary case, is
    // never named.
    if !window.channel.is_release() {
        none = none.child(
            text(window.channel.as_str().to_owned())
                .key("channel")
                .font(kit.ty.small)
                .color(kit.c.text_muted),
        );
    }
    none.child(
        text(CHOOSE)
            .key("choose-session")
            .font(kit.ty.small)
            .color(kit.c.text_muted),
    )
}

/// The row a Session that failed to open stands as: why, as its Server said, and the way to ask for it again.
fn failed_to_open(error: &str, kit: &Kit) -> El {
    col().w_full().grow(1.0).center().px(INSET).child(
        row()
            .key("opening-failed")
            .w_full()
            .max_w(COLUMN)
            .gap(12.0)
            .center_y()
            .padding(12.0)
            .radius(kit.radius.lg)
            .fill(kit.c.layer_01)
            .border(1.0, kit.c.border_base)
            .child(icon(kit.glyph.circle_x, 16.0).color(kit.c.danger.icon))
            .child(
                text(error.to_owned())
                    .key("opening-error")
                    .font(kit.ty.body)
                    .color(kit.c.text_base)
                    .selectable(true)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                Button::new(TRY_AGAIN)
                    .variant(ButtonVariant::Contrast)
                    .on_press(Window::open_again)
                    .build(kit)
                    .key("opening-retry"),
            ),
    )
}

/// The Transcript: the rows the model keeps, each built only in view and kept while its revision stands.
fn transcript(
    window: &Window,
    session: &SessionReference,
    drawing: Rc<Drawing>,
    version: u64,
) -> El {
    let (count, keys_version) = window
        .model
        .transcript_rows()
        .map_or((0, KeysVersion::default()), |rows| {
            (rows.len(), rows.keys_version())
        });
    let rows = col()
        .key("rows")
        .w_full()
        .max_w(COLUMN)
        .min_w(0.0)
        .growth(GrowthSpec {
            edge: rune::edge::FAST_FEATHER,
            ..GrowthSpec::default()
        })
        // One drag crosses every Message: the list is the one selection, and each Message's Markdown clears its own.
        .selection_group(true)
        .virtual_rows(
            count,
            ROW_ESTIMATE,
            |window: &Window, at| {
                Cow::Owned(
                    window
                        .model
                        .transcript_rows()
                        .and_then(|rows| rows.get(at).map(|row| row.key.to_string()))
                        .unwrap_or_default(),
                )
            },
            move |window: &Window, at| {
                let Some(row) = window
                    .model
                    .transcript_rows()
                    .and_then(|rows| rows.get(at).copied())
                else {
                    return el();
                };
                let key = row.key.to_string();
                memo(key.clone(), (row.revision, version), || {
                    let view = window
                        .model
                        .open()
                        .reference()
                        .and_then(|open| window.model.view(open));
                    let step = |activity: &Activity| {
                        view.map_or(FoldStep::Folded, |view| {
                            view.read(|folds, _, _| resolved_fold_step(folds, activity))
                        })
                    };
                    window
                        .model
                        .read_transcript_row(at, |units| drawn_row(&key, units, &drawing, &step))
                        .unwrap_or_else(el)
                })
            },
        )
        .virtual_rows_version(keys_version)
        .virtual_rows_append_only();
    col()
        .key(viewport_key(session))
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .min_w(0.0)
        .px(INSET)
        .items_center()
        .scroll(ScrollSpec::stick_bottom())
        .child(rows)
}

/// The step each Activity's Fold stands at, as the model resolves it for the reader's view.
type Steps<'a> = dyn Fn(&Activity) -> FoldStep + 'a;

/// One row of the Transcript, keyed `key`, drawing `units`: a Turn Fold and what it opens onto, or one unit. A
/// secondary press anywhere in it opens the menu a selection or a link offers.
fn drawn_row(key: &str, units: &[TranscriptUnit<'_>], drawing: &Drawing, step: &Steps<'_>) -> El {
    let row = match units {
        [TranscriptUnit::TurnFold(marker), work @ ..] => {
            turn_fold(key, *marker, work, drawing, step)
        }
        [unit, ..] => {
            let streaming = matches!(
                unit,
                TranscriptUnit::Message(message, _) if message.status == MessageStatus::Streaming
            );
            drawn_unit(key, unit, drawing, step).streaming(streaming)
        }
        [] => el(),
    };
    row.py(6.0)
        .on_secondary_press(|window: &mut Window, press, tx| window.offer_copy(press, None, tx))
}

/// A Turn Fold's row: its marker, and while it stands open the work it opens onto beside a rule down its leading
/// edge, gliding open and shut on its own spring.
fn turn_fold(
    key: &str,
    marker: TurnMarker,
    work: &[TranscriptUnit<'_>],
    drawing: &Drawing,
    step: &Steps<'_>,
) -> El {
    let k = &drawing.kit;
    let c = &k.c;
    let open = !marker.folded;
    let (outcome, tint) = match marker.outcome {
        SettledTurn::Completed => (k.glyph.check, c.success.icon),
        SettledTurn::Interrupted => (k.glyph.close, c.warning.icon),
        SettledTurn::Failed => (k.glyph.circle_x, c.danger.icon),
    };
    let marker_key = marker_key(key);
    let turn_id = marker.turn_id;
    let pressed = marker_key.clone();
    let head = k
        .interactive(
            row()
                .key(marker_key)
                .w_full()
                .h(MARKER_HEIGHT)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(k.radius.sm)
                .child(chevron(open, k))
                .child(icon(outcome, 12.0).color(tint))
                .child(
                    text(marker.label())
                        .font(k.ty.small_medium)
                        .color(c.text_muted),
                )
                .children(counted(marker.work, k))
                .child(el().grow(1.0).h(1.0).fill(c.border_muted)),
        )
        .role("button")
        .label(marker.spoken())
        .expanded(open)
        .on_press_tx(move |window: &mut Window, tx| {
            tx.keep_on_screen(pressed.clone());
            window.toggle_turn(turn_id);
        });
    let mut fold = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(head);
    if open {
        let mut opened = col().w_full().grow(1.0).min_w(0.0).gap(6.0);
        for unit in work {
            let unit = match unit {
                TranscriptUnit::TurnMember(inner) => inner.as_ref(),
                other => other,
            };
            opened = opened.child(drawn_unit(&unit.key().to_string(), unit, drawing, step));
        }
        fold = fold.child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(12.0)
                .pl(11.0)
                .child(el().w(2.0).self_stretch().radius(1.0).fill(c.border_base))
                .child(opened),
        );
    }
    fold.fold_glide(FOLD_GLIDE)
}

/// The counts a marker names after its words, faint: `1 tool · 1 command · 1 edit`.
fn counted(work: WorkTally, k: &Kit) -> Option<El> {
    let counts = work.counts();
    (!counts.is_empty()).then(|| {
        text(counts.join(" · "))
            .font(k.ty.small)
            .color(k.c.text_faint)
    })
}

/// The chevron a marker opens and shuts by, pointing down while it stands open.
fn chevron(open: bool, k: &Kit) -> El {
    icon(
        if open {
            k.glyph.chevron_down
        } else {
            k.glyph.caret_right
        },
        12.0,
    )
    .color(k.c.icon_muted)
}

/// One unit, keyed `key`: a Message, a Prompt not yet delivered, a Group and what it opens onto, or an Activity's
/// line.
fn drawn_unit(key: &str, unit: &TranscriptUnit<'_>, drawing: &Drawing, step: &Steps<'_>) -> El {
    let k = &drawing.kit;
    let unit_el = col().key(key.to_owned()).w_full().min_w(0.0);
    match unit {
        TranscriptUnit::Message(message, _) if message.role == MessageRole::User => unit_el.child(
            prompt(key, &message.content, message.attachments.len(), k, false),
        ),
        TranscriptUnit::Message(message, _) => unit_el.child(
            Markdown::new(message.content.as_str())
                .style(drawing.markdown.clone())
                .selectable(true)
                .streaming(message.status == MessageStatus::Streaming)
                .on_link_tx(|window: &mut Window, url: &str, tx: &mut Tx| {
                    window.services.links.open(tx, url);
                })
                .on_link_secondary(|window: &mut Window, url: &str, press, tx: &mut Tx| {
                    window.offer_copy(press, Some(url.to_owned()), tx);
                })
                .build(k)
                // As built, a Markdown is a selection group of its own and a drag would stop at its end.
                .selection_group(false)
                .key(text_key(key))
                .w_full()
                .min_w(0.0),
        ),
        TranscriptUnit::Provisional(pending) => unit_el.child(prompt(
            key,
            &pending.prompt.text,
            pending.prompt.attachments.len(),
            k,
            true,
        )),
        TranscriptUnit::Group {
            kind,
            members,
            expanded,
        } => group(key, *kind, members, *expanded, k),
        TranscriptUnit::Activity(activity) => {
            unit_el.child(activity_row(key, activity, step(activity), k))
        }
        // A member stands under its Group's marker, in from it.
        TranscriptUnit::GroupMember(activity) => {
            unit_el
                .pl(MEMBER_INDENT)
                .child(activity_row(key, activity, step(activity), k))
        }
        TranscriptUnit::TurnMember(inner) => drawn_unit(key, inner, drawing, step),
        // A Turn Fold heads its own row, never one inside another's.
        TranscriptUnit::TurnFold(marker) => turn_fold(key, *marker, &[], drawing, step),
    }
}

/// A Prompt: a bubble at the right of the column, named for whose it is and how many Attachments it binds. One not
/// yet delivered is drawn muted.
fn prompt(key: &str, said: &str, attachments: usize, k: &Kit, pending: bool) -> El {
    let label = match attachments {
        0 => "You".to_owned(),
        1 => "You, 1 attachment".to_owned(),
        many => format!("You, {many} attachments"),
    };
    row().w_full().min_w(0.0).justify_end().child(
        col()
            .max_w(BUBBLE)
            .shrink()
            .min_w(0.0)
            .padding(12.0)
            .radius(k.radius.lg)
            .fill(k.c.layer_02)
            .role("group")
            .label(label)
            .child(
                text(said.to_owned())
                    .key(text_key(key))
                    .font(k.ty.body)
                    .color(if pending {
                        k.c.text_muted
                    } else {
                        k.c.text_base
                    })
                    .selectable(true)
                    .wrap()
                    .min_w(0.0),
            ),
    )
}

/// A Group, keyed `key`: its marker, and while it stands open what it opens onto: a work Group its members, each a
/// unit the model plans after it, and a Reasoning Group its members' prose.
fn group(key: &str, kind: GroupableKind, members: &[&Activity], expanded: bool, k: &Kit) -> El {
    let c = &k.c;
    let group_id = members[0].id();
    let (lead, shown, spoken) = match kind {
        GroupableKind::Work => work_marker(members, k),
        GroupableKind::Reasoning => reasoning_marker(members, k),
    };
    let marker_key = marker_key(key);
    let pressed = marker_key.clone();
    let head = k
        .interactive(
            row()
                .key(marker_key)
                .w_full()
                .h(MARKER_HEIGHT)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(k.radius.sm)
                .child(chevron(expanded, k))
                .child(lead)
                .child(shown.min_w(0.0).shrink()),
        )
        .role("button")
        .label(spoken)
        .expanded(expanded)
        .on_press_tx(move |window: &mut Window, tx| {
            tx.keep_on_screen(pressed.clone());
            window.press_group(group_id, !expanded);
        });
    let mut drawn = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(head);
    if expanded && kind == GroupableKind::Reasoning {
        let mut prose = col().w_full().min_w(0.0).gap(6.0).pl(26.0);
        for member in members {
            if let Activity::Reasoning { content, .. } = member
                && !content.trim().is_empty()
            {
                prose = prose.child(
                    text(content.trim().to_owned())
                        .font(k.ty.small)
                        .color(c.text_muted)
                        .selectable(true)
                        .wrap()
                        .min_w(0.0),
                );
            }
        }
        drawn = drawn.child(prose);
    }
    drawn
}

/// A work Group's marker: the Spinner while a member runs, otherwise the worst way a member settled, then its counts
/// kind by kind, then the member running or how many settled short; and all of that in words.
fn work_marker(members: &[&Activity], k: &Kit) -> (El, El, String) {
    let c = &k.c;
    let counts = WorkTally::of(members.iter().copied()).counts();
    let running = running_member(members);
    let tally = SettledTally::of(members);
    let lead = match (running, tally.worst()) {
        (Some(_), _) => Spinner::new().size(12.0).color(c.info.icon).build(k),
        (None, Some(CutShort::Failed)) => icon(k.glyph.circle_x, 12.0).color(c.danger.icon),
        (None, Some(CutShort::Stopped)) => icon(k.glyph.close, 12.0).color(c.warning.icon),
        (None, None) => icon(k.glyph.check, 12.0).color(c.success.icon),
    };
    let mut shown = row().gap(6.0).center_y().child(
        text(counts.join(" · "))
            .font(k.ty.small_medium)
            .color(c.text_muted),
    );
    let mut spoken = counts;
    if let Some(member) = running {
        let what = activity_line(member);
        shown = shown.child(
            text(format!("Running {what}"))
                .font(k.ty.small)
                .color(c.text_faint)
                .truncate()
                .min_w(0.0),
        );
        spoken.push(format!("running {what}"));
    } else {
        for (way, count) in tally.counts() {
            shown = shown.child(text(count.clone()).font(k.ty.small).color(match way {
                CutShort::Failed => c.danger.fg,
                CutShort::Stopped => c.warning.fg,
            }));
            spoken.push(count);
        }
    }
    (lead, shown, spoken.join(", "))
}

/// A Reasoning Group's marker: where its run arrived, in the words for its latest block's state and the heading it
/// led with, with how long the run took once it has settled.
fn reasoning_marker(members: &[&Activity], k: &Kit) -> (El, El, String) {
    let c = &k.c;
    let latest = members.iter().rev().find_map(|member| match member {
        Activity::Reasoning { status, title, .. } => Some((*status, title.as_deref())),
        _ => None,
    });
    let (status, title) = latest.unwrap_or((ActivityStatus::Completed, None));
    let header = reasoning_header(reasoning_label(status), title);
    let live = status == ActivityStatus::Active;
    let lead = if live {
        Spinner::new().size(12.0).color(c.info.icon).build(k)
    } else {
        icon_glyph(shaman_icons::activity::REASONING, 12.0, c.icon_muted)
    };
    let spent = (!live)
        .then(|| {
            members
                .iter()
                .filter_map(|member| match member {
                    Activity::Reasoning { duration_ms, .. } => *duration_ms,
                    _ => None,
                })
                .reduce(u64::saturating_add)
        })
        .flatten();
    let mut shown = header.clone();
    let mut spoken = header;
    if let Some(spent) = spent {
        shown.push_str(&format!(" · {}", humanized_duration(spent)));
        spoken.push_str(&format!(", {}", spoken_duration(spent)));
    }
    let shown = text(shown)
        .font(k.ty.small_medium)
        .color(c.text_muted)
        .truncate();
    (lead, shown, spoken)
}

/// One Activity's line, keyed by its unit: the glyph of its kind in the colour of how it stands, then what it was,
/// and in words its kind, what it was and how it stands. One that folds says whether its Fold stands open, at `step`:
/// what it opens onto is drawn by the next surface to come.
fn activity_row(key: &str, activity: &Activity, step: FoldStep, k: &Kit) -> El {
    let c = &k.c;
    let status = activity.status();
    let tint = match status {
        Some(ActivityStatus::Active) => c.info.icon,
        Some(ActivityStatus::Failed) => c.danger.icon,
        Some(ActivityStatus::Interrupted) => c.warning.icon,
        _ => match activity {
            Activity::Error { .. } => c.danger.icon,
            _ => c.icon_muted,
        },
    };
    let what = activity_line(activity);
    let mut spoken = vec![kind_word(activity).to_owned()];
    if !what.is_empty() && what != kind_word(activity) {
        spoken.push(what.clone());
    }
    if let Some(standing) = status.and_then(status_word) {
        spoken.push(standing.to_owned());
    }
    let mut line = row()
        .w_full()
        .min_w(0.0)
        .h(MARKER_HEIGHT)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .role("group")
        .label(spoken.join(", "));
    if WorkKind::of(activity).is_some() {
        line = line.expanded(step != FoldStep::Folded);
    }
    line.child(icon_glyph(kind_glyph(activity), 13.0, tint))
        .child(
            text(what)
                .key(text_key(key))
                .font(k.ty.mono)
                .color(c.text_muted)
                .selectable(true)
                .truncate()
                .min_w(0.0),
        )
}

/// A glyph of the Icon Catalog's, as the app's icons draw one.
fn icon_glyph(glyph: char, size: f32, color: rune::Color) -> El {
    crate::icons::glyph(glyph, size, color)
}

/// The glyph an Activity's kind is drawn with.
fn kind_glyph(activity: &Activity) -> char {
    use shaman_icons::activity;
    match activity {
        Activity::Command { .. } => activity::COMMAND,
        Activity::ToolCall { .. } => activity::TOOL_CALL,
        Activity::FileChange { .. } => activity::FILE_CHANGE,
        Activity::Reasoning { .. } => activity::REASONING,
        Activity::Approval { .. } => activity::APPROVAL,
        Activity::Questionnaire { .. } => activity::QUESTIONNAIRE,
        Activity::Subagent { .. } => activity::SUBAGENT,
        Activity::Subsession { .. } => activity::SUBSESSION,
        Activity::Status { .. } => activity::STATUS,
        Activity::Error { .. } => activity::ERROR,
        Activity::Compaction { .. } => activity::COMPACTION,
        Activity::Route { .. } => activity::ROUTE,
        Activity::Reroute { .. } => activity::REROUTE,
        Activity::Move { .. } => activity::MOVE,
        _ => activity::UNKNOWN,
    }
}

/// An Activity's kind as a screen reader says it, first of what its row says.
fn kind_word(activity: &Activity) -> &'static str {
    match activity {
        Activity::Command { .. } => "Command",
        Activity::ToolCall { .. } => "Tool call",
        Activity::FileChange { .. } => "Edit",
        Activity::Reasoning { .. } => "Reasoning",
        Activity::Approval { .. } => "Approval",
        Activity::Questionnaire { .. } => "Question",
        Activity::Subagent { .. } => "Subagent",
        Activity::Subsession { .. } => "Subsession",
        Activity::Status { .. } => "Status",
        Activity::Error { .. } => "Error",
        Activity::Compaction { .. } => "Compaction",
        Activity::Route { .. } | Activity::Reroute { .. } => "Route",
        Activity::Move { .. } => "Move",
        _ => "Activity",
    }
}

/// How an Activity stands, in the word a screen reader says for what its glyph's colour shows.
fn status_word(status: ActivityStatus) -> Option<&'static str> {
    match status {
        ActivityStatus::Active => Some("running"),
        ActivityStatus::Completed => Some("completed"),
        ActivityStatus::Failed => Some("failed"),
        ActivityStatus::Interrupted => Some("stopped"),
        ActivityStatus::Unknown => None,
    }
}

/// What an Activity was, in a line.
fn activity_line(activity: &Activity) -> String {
    let first = |text: &str| text.lines().next().unwrap_or_default().to_owned();
    match activity {
        Activity::Command { command, .. } => first(command),
        Activity::ToolCall { name, input, .. } if input.is_empty() => name.clone(),
        Activity::ToolCall { name, input, .. } => format!("{name} {}", first(input)),
        Activity::Reasoning { status, title, .. } => {
            reasoning_header(reasoning_label(*status), title.as_deref())
        }
        Activity::FileChange { changes, .. } => changes
            .iter()
            .filter_map(|change| match change {
                FileChange::Add { path }
                | FileChange::Delete { path }
                | FileChange::Update { path, .. } => Some(path.display().to_string()),
                FileChange::Unknown => None,
            })
            .collect::<Vec<_>>()
            .join(", "),
        Activity::Status { text, .. } | Activity::Error { text, .. } => first(text),
        Activity::Subagent { name, .. } => name.clone(),
        _ => String::new(),
    }
}

impl Window {
    /// Flips one settled Turn between its marker and the work behind it, as pressing its marker does.
    pub(crate) fn toggle_turn(&mut self, turn_id: TurnId) {
        self.act(ReaderAct::Command(SemanticSessionCommand {
            id: SemanticCommandId::TranscriptTurnToggle,
            subject: CommandSubject::Turn(turn_id),
            context: CommandContext::default(),
        }));
    }

    /// Opens a Group holding its members back, or collapses one standing open, as pressing its marker does.
    pub(crate) fn press_group(&mut self, group_id: ActivityId, collapsed: bool) {
        self.act(ReaderAct::Press(PressedUnit::Group {
            group_id,
            press: UnitPress {
                on_marker: true,
                on_header: true,
                hides_content: collapsed,
            },
        }));
    }

    /// Asks again for the Session that failed to open, as "Try again" does.
    fn open_again(&mut self) {
        if let Some(route) = self.model.open().route().cloned() {
            self.open_session(route);
        }
    }

    /// Opens the menu a secondary press at `press` offers: "Copy" where there is a selection, and "Copy link" where it
    /// fell on the link to `link`, and nothing else. Where it offers neither, nothing opens.
    fn offer_copy(&mut self, press: PointerPress, link: Option<String>, tx: &mut Tx) {
        let selected = tx
            .text_selection()
            .map(|selection| selection.text().to_owned())
            .filter(|selected| !selected.is_empty());
        let mut menu = PopupMenu::new();
        if selected.is_some() {
            menu = menu.item(PopupItem::new(COPY.0, COPY.1));
        }
        if link.is_some() {
            menu = menu.item(PopupItem::new(COPY_LINK.0, COPY_LINK.1));
        }
        if menu.entries().is_empty() {
            return;
        }
        tx.popup_menu(menu, press, move |window: &mut Window, picked, tx| {
            let copied = match picked {
                Some(id) if id == COPY.0 => selected.clone(),
                Some(id) if id == COPY_LINK.0 => link.clone(),
                _ => None,
            };
            if let Some(copied) = copied {
                window.services.clipboard.copy(tx, copied);
            }
        });
    }

    /// Applies one act of the reader's to the model, as a press in the Transcript asks.
    fn act(&mut self, act: ReaderAct) {
        self.apply_and_reply(ClientEvent::Reader(act));
    }
}

/// The composer: Return sends what it holds to the open Session, and the composer line over it says what became of
/// that where the model has something to say. It stands in the column, no wider than its cap.
fn composer(window: &Window, kit: &Kit) -> El {
    let field = text_input(&window.composer, kit.ty.body)
        .key("composer")
        .label("Prompt")
        .placeholder(PLACEHOLDER, kit.c.text_faint)
        .color(kit.c.text_base)
        .w_full()
        .padding(12.0)
        .radius(10.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        .on_edit(|window: &mut Window| &mut window.composer)
        .on_input_change(|window: &mut Window, _| window.composed())
        .on_submit(|window: &mut Window, _| window.submit());
    let mut foot = col().key("composer-foot").w_full().max_w(COLUMN).gap(6.0);
    if let Some(said) = window.model.composer_line() {
        foot = foot.child(
            text(said.to_owned())
                .key("composer-line")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    col()
        .w_full()
        .px(INSET)
        .pb(INSET)
        .items_center()
        .child(foot.child(field))
}

#[cfg(test)]
mod tests;
