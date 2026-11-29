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
//! - **A Turn Fold opens in place**: its row holds its marker and the work it opens onto, which the model keeps in
//!   the one row with it, up to what the fold keeps outside it (a steer, a Route, the answer), which stands as a row
//!   of its own open or shut. Each later run of its work has a row of its own after what broke it, there while the
//!   fold is and at no height while it stands shut, so the Transcript keeps the order things happened in and no key
//!   moves as the fold opens. The fold's rows glide open and shut on a spring of their own ([`FOLD_GLIDE`]), its
//!   marker held where it stood on screen. A Turn still working has no fold, and its work stands unfolded.
//! - **A Group** opens in place onto its members; what a member opens onto is drawn by the next surface to come.
//!
//! One drag selects across Messages, every Message's own selection group being cleared, and copies as Rune copies it
//! (the crate's `AGENTS.md` says why ⌘C is Rune's).
//! A secondary press offers "Copy" where there is a selection and "Copy link" on a link, and nothing else, in place of
//! Rune's own menu; a link opens in the system's browser. Both go through the app's OS services (`src/os.rs`).
//!
//! Each unit is drawn under its key, the model's spelling of it, and says to a screen reader in its name, in the words
//! the model gives it, what its colour and its icons carry; one that opens says whether it is open as its state.
//!
//! A Session on its way open is blank, then says it is loading, as the model says: the model keeps when its quiet
//! time ends, and the runtime's timer wakes the window then (`Wants::opening_loading`).

use std::borrow::Cow;
use std::path::PathBuf;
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
use shaman_client_model::session::OpeningLoading;
use shaman_client_model::transcript::{
    CutShort, GroupableKind, KeysVersion, MemberSummary, ReasoningRun, RowKey, SettledTally,
    SettledTurn, TranscriptUnit, TurnMarker, WorkTally, activity_kind, reasoning_header,
    reasoning_label, running_member, unknown_activity,
};
use shaman_client_model::view::{PressedUnit, UnitPress};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, MessageRole, MessageStatus, SessionReference, TurnId,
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

/// What goes back to the list from a Session that failed to open and is known to have been deleted.
pub(crate) const BACK_TO_SESSIONS: &str = "Back to sessions";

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

/// What the Transcript is drawn in, held once for every row the list builds.
struct Drawing {
    kit: Kit,
    markdown: MarkdownStyle,
    /// Where the Session works, which the paths its work touched are named from.
    workspace: PathBuf,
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
        let departed = open
            .route()
            .is_some_and(|route| window.model.has_departed(route));
        return pane.child(failed_to_open(error, departed, kit));
    }
    // Its Title is the band's, which heads the main view.
    let (Some(reference), Some(snapshot)) = (open.reference(), open.snapshot()) else {
        // On its way: blank for its quiet time, then saying so.
        if open.loading() == OpeningLoading::Said {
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
        workspace: snapshot.session.execution_directory.path.clone(),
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

/// The row a Session that failed to open stands as: why, as its Server said, and the way to ask for it again, or where
/// the Session is known to have been `departed`, deleted, the way back to the list in its place, since asking again
/// could only fail.
fn failed_to_open(error: &str, departed: bool, kit: &Kit) -> El {
    let action = if departed {
        Button::new(BACK_TO_SESSIONS)
            .on_press(Window::leave_session)
            .build(kit)
            .key("opening-back")
    } else {
        Button::new(TRY_AGAIN)
            .variant(ButtonVariant::Contrast)
            .on_press(Window::open_again)
            .build(kit)
            .key("opening-retry")
    };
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
            .child(action),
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
                let fold_run = matches!(row.key, RowKey::FoldRun(_));
                memo(key.clone(), (row.revision, version), || {
                    window
                        .model
                        .read_transcript_row(at, |units| {
                            if fold_run {
                                fold_run_row(&key, units, &drawing)
                            } else {
                                drawn_row(&key, units, &drawing)
                            }
                        })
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

/// One row of the Transcript, keyed `key`, drawing `units`: a Turn Fold and what it opens onto, or one unit. A
/// secondary press anywhere in it opens the menu a selection or a link offers.
fn drawn_row(key: &str, units: &[TranscriptUnit<'_>], drawing: &Drawing) -> El {
    let row = match units {
        [TranscriptUnit::TurnFold(marker), work @ ..] => turn_fold(key, *marker, work, drawing),
        [unit, ..] => {
            let streaming = matches!(
                unit,
                TranscriptUnit::Message(message, _) if message.status == MessageStatus::Streaming
            );
            drawn_unit(key, unit, drawing).streaming(streaming)
        }
        [] => el(),
    };
    row.py(6.0)
        .on_secondary_press(|window: &mut Window, press, tx| window.offer_copy(press, None, tx))
}

/// A run of a Turn Fold's work after the first, keyed `key`: a row there while the fold is, open or shut, after what
/// the fold keeps outside it that broke the work (a steer, a Route, the answer). While the fold stands open it holds
/// the run beside the fold's rule; while it stands shut it holds nothing and stands at no height. It glides open and
/// shut on the fold's spring, as the fold's own row does.
fn fold_run_row(key: &str, units: &[TranscriptUnit<'_>], drawing: &Drawing) -> El {
    let mut run = col().key(key.to_owned()).w_full().min_w(0.0);
    if !units.is_empty() {
        run = run
            .pb(6.0)
            .child(disclosed(units, drawing))
            .on_secondary_press(|window: &mut Window, press, tx| {
                window.offer_copy(press, None, tx)
            });
    }
    run.fold_glide(FOLD_GLIDE)
}

/// The work an open Turn Fold discloses in one of its rows, beside a rule down its leading edge.
fn disclosed(units: &[TranscriptUnit<'_>], drawing: &Drawing) -> El {
    let mut opened = col().w_full().grow(1.0).min_w(0.0).gap(6.0);
    for unit in units {
        let unit = match unit {
            TranscriptUnit::TurnMember(inner) => inner.as_ref(),
            other => other,
        };
        opened = opened.child(drawn_unit(&unit.key().to_string(), unit, drawing));
    }
    row()
        .w_full()
        .min_w(0.0)
        .gap(12.0)
        .pl(11.0)
        .child(
            el().w(2.0)
                .self_stretch()
                .radius(1.0)
                .fill(drawing.kit.c.border_base),
        )
        .child(opened)
}

/// A Turn Fold's row: its marker, and while it stands open the work it opens onto up to what the fold keeps outside
/// it, beside a rule down its leading edge, gliding open and shut on its own spring. A later run of its work has a
/// row of its own ([`fold_run_row`]).
fn turn_fold(key: &str, marker: TurnMarker, work: &[TranscriptUnit<'_>], drawing: &Drawing) -> El {
    let k = &drawing.kit;
    let c = &k.c;
    let open = !marker.folded;
    let (outcome, _) = mark(Standing::of_turn(marker.outcome), k);
    let marker_key = marker_key(key);
    let turn_id = marker.turn_id;
    let pressed = marker_key.clone();
    let head = k
        .interactive(
            row()
                .key(marker_key.clone())
                .w_full()
                .h(MARKER_HEIGHT)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(k.radius.sm)
                .child(chevron(open, k))
                .child(outcome)
                .child(
                    text(marker.counted())
                        .key(text_key(&marker_key))
                        .font(k.ty.small_medium)
                        .color(c.text_muted),
                )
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
    // The model keeps in the fold's row only the units it disclosed before the first it keeps outside it.
    if open && !work.is_empty() {
        fold = fold.child(disclosed(work, drawing));
    }
    fold.fold_glide(FOLD_GLIDE)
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
fn drawn_unit(key: &str, unit: &TranscriptUnit<'_>, drawing: &Drawing) -> El {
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
        } => group(key, *kind, members, *expanded, drawing),
        TranscriptUnit::Activity(activity) => unit_el.child(activity_row(key, activity, drawing)),
        // A member stands under its Group's marker, in from it.
        TranscriptUnit::GroupMember(activity) => unit_el
            .pl(MEMBER_INDENT)
            .child(activity_row(key, activity, drawing)),
        TranscriptUnit::TurnMember(inner) => drawn_unit(key, inner, drawing),
        // A Turn Fold heads its own row, never one inside another's.
        TranscriptUnit::TurnFold(marker) => turn_fold(key, *marker, &[], drawing),
    }
}

/// A Prompt: a bubble at the right of the column. It says to a screen reader whose it is, then its text, then how many
/// Attachments it binds; one not yet delivered is drawn muted, and says so.
fn prompt(key: &str, said: &str, attachments: usize, k: &Kit, pending: bool) -> El {
    let mut bubble = col()
        .max_w(BUBBLE)
        .shrink()
        .min_w(0.0)
        .padding(12.0)
        .radius(k.radius.lg)
        .fill(k.c.layer_02)
        .role("group")
        .label(if pending {
            "You, not yet delivered"
        } else {
            "You"
        });
    match attachments {
        0 => {}
        1 => bubble = bubble.description("1 attachment"),
        many => bubble = bubble.description(format!("{many} attachments")),
    }
    row().w_full().min_w(0.0).justify_end().child(
        bubble.child(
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
fn group(
    key: &str,
    kind: GroupableKind,
    members: &[&Activity],
    expanded: bool,
    drawing: &Drawing,
) -> El {
    let k = &drawing.kit;
    let c = &k.c;
    let group_id = members[0].id();
    let (lead, shown, spoken) = match kind {
        GroupableKind::Work => work_marker(members, drawing),
        GroupableKind::Reasoning => reasoning_marker(members, k),
    };
    let marker_key = marker_key(key);
    let pressed = marker_key.clone();
    let head = k
        .interactive(
            row()
                .key(marker_key.clone())
                .w_full()
                .h(MARKER_HEIGHT)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(k.radius.sm)
                .child(chevron(expanded, k))
                .child(lead)
                .child(shown.key(text_key(&marker_key)).min_w(0.0).shrink()),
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
        let mut prose = col()
            .key(format!("{key}-prose"))
            .w_full()
            .min_w(0.0)
            .gap(6.0)
            .pl(26.0);
        for member in members {
            if let Activity::Reasoning { title, content, .. } = member {
                if let Some(title) = title.as_deref().filter(|title| !title.trim().is_empty()) {
                    prose = prose.child(
                        text(title.to_owned())
                            .font(k.ty.small_medium)
                            .color(c.text_muted)
                            .selectable(true)
                            .wrap()
                            .min_w(0.0),
                    );
                }
                if !content.trim().is_empty() {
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
        }
        drawn = drawn.child(prose);
    }
    drawn
}

/// A work Group's marker: the Spinner while a member runs, otherwise the worst way a member settled, then its counts
/// kind by kind, then the member running or how many settled short; and all of that in words.
fn work_marker(members: &[&Activity], drawing: &Drawing) -> (El, El, String) {
    let k = &drawing.kit;
    let c = &k.c;
    let counts = WorkTally::of(members.iter().copied()).counts();
    let running = running_member(members);
    let tally = SettledTally::of(members);
    let lead = match (running, tally.worst()) {
        (Some(_), _) => Spinner::new().size(12.0).color(c.info.icon).build(k),
        (None, worst) => mark(Standing::settled(worst), k).0,
    };
    let mut shown = row().gap(6.0).center_y().child(
        text(counts.join(" · "))
            .font(k.ty.small_medium)
            .color(c.text_muted),
    );
    let mut spoken = counts;
    if let Some(member) = running {
        let what = activity_line(member, &drawing.workspace);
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
            shown = shown.child(
                text(count.clone())
                    .font(k.ty.small)
                    .color(mark(Standing::Short(way), k).1),
            );
            spoken.push(count);
        }
    }
    (lead, shown, spoken.join(", "))
}

/// How a piece of work stands, as its mark shows it: a Turn Fold's, a Group's or an Activity's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Standing {
    Running,
    Done,
    /// Settled short of success, one way or the other.
    Short(CutShort),
}

impl Standing {
    fn of_turn(outcome: SettledTurn) -> Standing {
        match outcome {
            SettledTurn::Completed => Standing::Done,
            SettledTurn::Interrupted => Standing::Short(CutShort::Stopped),
            SettledTurn::Failed => Standing::Short(CutShort::Failed),
        }
    }

    /// Settled, the worst way any of its parts settled short, if any did.
    fn settled(worst: Option<CutShort>) -> Standing {
        worst.map_or(Standing::Done, Standing::Short)
    }

    fn of_activity(activity: &Activity) -> Standing {
        match (activity, activity.status()) {
            (_, Some(ActivityStatus::Active)) => Standing::Running,
            (Activity::Error { .. }, _) | (_, Some(ActivityStatus::Failed)) => {
                Standing::Short(CutShort::Failed)
            }
            (_, Some(ActivityStatus::Interrupted)) => Standing::Short(CutShort::Stopped),
            _ => Standing::Done,
        }
    }
}

/// The mark how a piece of work stands is drawn as, and the colour it is drawn in: the one place a standing becomes a
/// glyph and a colour. Running, the Spinner; done, the tick; settled short, the cross of a stop or a failure.
fn mark(standing: Standing, k: &Kit) -> (El, rune::Color) {
    let c = &k.c;
    let (glyph, tint) = match standing {
        Standing::Running => {
            return (
                Spinner::new().size(12.0).color(c.info.icon).build(k),
                c.info.icon,
            );
        }
        Standing::Done => (k.glyph.check, c.success.icon),
        Standing::Short(CutShort::Stopped) => (k.glyph.close, c.warning.icon),
        Standing::Short(CutShort::Failed) => (k.glyph.circle_x, c.danger.icon),
    };
    (icon(glyph, 12.0).color(tint), tint)
}

/// A Reasoning Group's marker: where its run arrived, in the model's words ([`ReasoningRun`]), led by the Spinner while
/// it thinks, otherwise the worst way a block settled short, or its kind's glyph.
fn reasoning_marker(members: &[&Activity], k: &Kit) -> (El, El, String) {
    let c = &k.c;
    let run = ReasoningRun::of(members);
    let lead = match (run.live, run.tally.worst()) {
        (true, _) => mark(Standing::Running, k).0,
        (false, Some(worst)) => mark(Standing::Short(worst), k).0,
        (false, None) => crate::icons::glyph(shaman_icons::activity::REASONING, 12.0, c.icon_muted),
    };
    let shown = text(run.shown())
        .font(k.ty.small_medium)
        .color(c.text_muted)
        .truncate();
    (lead, shown, run.spoken())
}

/// One Activity's line, keyed by its unit: the glyph of its kind in the colour of how it stands, then what it was,
/// and in words its kind, what it was and how it stands. Nothing opens it yet, so it says nothing of being open: what
/// it opens onto is drawn by the next surface to come.
fn activity_row(key: &str, activity: &Activity, drawing: &Drawing) -> El {
    let k = &drawing.kit;
    let c = &k.c;
    let status = activity.status();
    // A line done is drawn quiet; any other standing in its mark's colour.
    let tint = match Standing::of_activity(activity) {
        Standing::Done => c.icon_muted,
        standing => mark(standing, k).1,
    };
    let what = activity_line(activity, &drawing.workspace);
    // An Activity of a kind this build does not know says what kind it was sent as in its line, which is all it says.
    let mut spoken = Vec::new();
    if !matches!(activity, Activity::Unknown { .. }) {
        spoken.push(activity_kind(activity).into_owned());
    }
    if !what.is_empty() && Some(&what) != spoken.first() {
        spoken.push(what.clone());
    }
    // A Reasoning block's kind is already the word for how it stands.
    if !matches!(activity, Activity::Reasoning { .. })
        && let Some(standing) = status.and_then(status_word)
    {
        spoken.push(standing.to_owned());
    }
    row()
        .w_full()
        .min_w(0.0)
        .h(MARKER_HEIGHT)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .role("group")
        .label(spoken.join(", "))
        .child(crate::icons::glyph(kind_glyph(activity), 13.0, tint))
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
        Activity::WatchOutcome { .. } => activity::WATCH_OUTCOME,
        _ => activity::UNKNOWN,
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

/// What an Activity was, in a line, as the TUI says it where it names one: a command, a Tool Call or a File Change as
/// a work Group's marker names its running member ([`MemberSummary`]), a Reasoning block by its header, one of a kind
/// this build does not know by the kind it was sent as, and the rest by their own words.
fn activity_line(activity: &Activity, workspace: &std::path::Path) -> String {
    let first = |text: &str| text.lines().next().unwrap_or_default().to_owned();
    match activity {
        Activity::Command { .. } | Activity::ToolCall { .. } | Activity::FileChange { .. } => {
            MemberSummary::of(activity, workspace).line()
        }
        Activity::Reasoning { status, title, .. } => {
            reasoning_header(reasoning_label(*status), title.as_deref())
        }
        Activity::Status { text, .. } | Activity::Error { text, .. } => first(text),
        Activity::Subagent { name, .. } => name.clone(),
        Activity::Unknown { kind, .. } => unknown_activity(kind),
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
