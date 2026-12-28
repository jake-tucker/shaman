//! The Session the main view has open: its Transcript and the composer beneath, under the band that heads it with
//! its Title (`src/band.rs`), or what stands in its place while it is on its way open or failed to open; with none
//! open, the Landing or the Provisional Session its first Prompt shows (`src/landing.rs`).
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
//! - **A Group** opens in place onto its members.
//! - **An Activity opens in place** by its line onto what the model says it opens onto at the step its Fold stands at
//!   ([`shaman_client_model::transcript::Opening`]): a command or a Tool Call onto its last six lines and then all of
//!   it, painted in the colours its escapes name (an ANSI colour from the theme's 16, any other as given); one still
//!   running onto its last three once `transcript.commandAutoExpand` grows it, as a tick past its delay does; a file a
//!   command or a Tool Call read, as its Provider says, onto the file, highlighted by its name, any numbers the read
//!   gave its lines in a gutter beside it; and a File Change onto its diff in unified view (with a button beside its
//!   line to open the Diff Sheet on it), while one still working or without a diff shows its paths alone and does not
//!   open. Opening one moves no row's key and draws again only the row it stands in.
//! - **The Working Indicator** follows the latest row until it reaches the composer, then stays there as the
//!   reader scrolls back, with Latest on its right ([`foot`]). Its elapsed time follows the Session's clock ([`poll`]).
//!
//! One drag selects across Messages, every Message's own selection group being cleared, and copies as Rune copies it
//! (the crate's `AGENTS.md` says why ⌘C is Rune's).
//! A secondary press offers "Copy" where there is a selection and "Copy link" on a link, and nothing else, in place of
//! Rune's own menu; a link opens in the system's browser. Both go through the app's OS services (`src/os.rs`).
//!
//! Each unit is drawn under its key, the model's spelling of it, and says to a screen reader in its name, in the words
//! the model gives it, what its colour and its icons carry; one that opens says whether it is open as its state. How a
//! piece of work stands takes the status role the model maps it to, painted from the theme.
//!
//! A Session on its way open is blank, then says it is loading, as the model says: the model keeps when its quiet
//! time ends, and the runtime's timer wakes the window then (`Wants::opening_loading`).

use std::borrow::Cow;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use rune::{
    El, GrowthSpec, PointerPress, PopupItem, PopupMenu, Span, Spring, Tx, col, el, icon, memo,
    rich, row, text,
};
use rune_kit::syntax::SyntaxTheme;
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Markdown, MarkdownStyle, Spinner};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::entrance::{
    ClientEvent, CommandContext, CommandSubject, ReaderAct, SemanticSessionCommand,
};
use shaman_client_model::keys::FocusedSurface;
use shaman_client_model::model_picker::ModelPicker;
use shaman_client_model::pairings::Pairings;
use shaman_client_model::pictures::{PictureSource, attachment_name};
use shaman_client_model::session::OpeningLoading;
use shaman_client_model::status::{StatusRole, WorkStanding};
use shaman_client_model::subagent_place::{Separator, SpawnPlaces};
use shaman_client_model::text_binding::{BindingKind, TextBindings};
use shaman_client_model::transcript::{
    ChangedPath, CutShort, FoldStep, GroupableKind, KeysVersion, MemberSummary, OUTPUT_TRUNCATED,
    Opening, OutputLine, PathChange, REASONING_PLACEHOLDER, REASONING_TRUNCATED, RowKey, RunStyle,
    SettledTally, ShownRead, TranscriptUnit, TurnMarker, WorkTally, activity_kind,
    compaction_activity_line, earlier_lines, move_activity_line, reasoning_header,
    reasoning_heading, reasoning_label, running_member, show_all_lines, unknown_activity,
    watch_outcome_line,
};
use shaman_client_model::view::{FoldDisclosure, PressedUnit, UnitPress};
use shaman_client_model::working::{
    WorkingIndicator, model_named, until_elapsed_moves, working_elapsed,
};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, AttachmentBinding, Message, MessageId, MessageRole,
    Origin, SessionReference, SessionTimestamp, TurnId,
};

use crate::diff_sheet;
use crate::theme::{self, Ansi, Styles};
use crate::window::Window;

pub(crate) mod foot;
pub(crate) mod nav;
pub(crate) use nav::TranscriptFocus;

/// Rune's accessible name cap, in bytes (spec E16: past 400 bytes a reader steps into the row).
const A11Y_NAME_MAX: usize = 400;

/// The widest the Session Content Column grows, in points: the prototype's cap, the composer's box no wider.
pub(crate) const COLUMN: f32 = 760.0;

/// The widest a Prompt's bubble grows, in points.
const BUBBLE: f32 = 520.0;

/// The spring a Turn Fold glides open and shut on, its own rather than the growth stack's.
pub(crate) const FOLD_GLIDE: Spring = Spring::new(0.16, 0.0);

/// A row's height before it is measured, in points.
const ROW_ESTIMATE: f32 = 64.0;

/// How far the column stands from the pane's sides, in points.
const INSET: f32 = 24.0;

/// How far a Group's member stands in from its Group's marker, in points.
const MEMBER_INDENT: f32 = 18.0;

/// How far what an Activity opens onto stands in from its line, in points: under what the line says, past its glyph.
const OPENED_INDENT: f32 = 26.0;

/// The height of a marker's line, a Turn Fold's or a Group's, in points.
const MARKER_HEIGHT: f32 = 26.0;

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

/// The key of the roving keyboard stop inside an Agent Message `listitem` keyed `unit`.
pub(crate) fn message_focus_key(unit: &str) -> String {
    format!("{unit}-focus")
}

/// The key of the marker a unit keyed `unit` opens and shuts by: a Turn Fold's, or a Group's.
pub(crate) fn marker_key(unit: &str) -> String {
    format!("{unit}-marker")
}

/// The key of the scroll viewport a Session's Transcript is read in: one for each Session, so each opens at its foot.
pub(crate) fn viewport_key(session: &SessionReference) -> String {
    format!("transcript-{}", session.session_id)
}

/// The key of what the unit keyed `unit` opens onto in place, while it stands open: a command's output, a file read,
/// the paths a File Change touched.
pub(crate) fn opened_key(unit: &str) -> String {
    format!("{unit}-opened")
}

/// The key of the line an Activity keyed `unit` stands as, which opens and shuts it where it opens onto anything.
pub(crate) fn line_key(unit: &str) -> String {
    format!("{unit}-line")
}

/// The key of what opens the Peek of a command keyed `unit` the rest of the way.
pub(crate) fn show_all_key(unit: &str) -> String {
    format!("{unit}-show-all")
}

/// The button that resumes following the Transcript.
pub(crate) const LATEST: &str = "transcript-latest";

/// The Working Indicator at the foot of the Transcript, including while reading back.
pub(crate) const WORKING_INDICATOR: &str = "working-indicator";

/// The key of the `"Subagents"` button on the Working Indicator while any
/// Subagents (or Sidekick Sessions) work beneath the open Session.
pub(crate) const WORKING_INDICATOR_SUBAGENTS: &str = "working-indicator-subagents";

/// The key of the `"Needs intervention"` badge on a Subagent's row in the
/// Transcript.
pub(crate) fn subagent_intervention_key(unit: &str) -> String {
    format!("{unit}-needs-intervention")
}

/// What the Transcript is drawn in, held once for every row the list builds.
struct Drawing {
    kit: Kit,
    markdown: MarkdownStyle,
    reasoning_markdown: MarkdownStyle,
    /// The colours of a file read's code.
    syntax: SyntaxTheme,
    /// The 16 ANSI colours a command's output is painted in.
    ansi: Ansi,
    /// Where the Session works, which the paths its work touched are named from.
    workspace: PathBuf,
    /// Which Server owns this Session, for fetching its Pictures and Attachments.
    origin: Origin,
    /// The open Session this Transcript belongs to, for roving keyboard focus.
    session: SessionReference,
    /// The Servers this Client reaches, through which a delegation's row opens the Subagent it spawned where it lives.
    pairings: Pairings,
    /// Theme/style version for Markdown frame cache keys.
    version: u64,
}

impl Drawing {
    /// What the Transcript names of where each delegation's Subagent was spawned, and reaches it through.
    fn spawn_places<'a>(&'a self, window: &'a Window) -> SpawnPlaces<'a> {
        SpawnPlaces {
            heading: &self.origin,
            pairings: &self.pairings,
            paths: window.model.checkouts_and_paths(),
        }
    }
}

/// The pane: the open Session, what stands in its place while it is on its way or failed to open, or what to do while
/// none is open. `version` names the styles the rows are drawn in, so a row drawn in other colours is drawn again.
pub(crate) fn view(window: &Window, styles: &Styles, version: u64, layer: &mut Vec<El>) -> El {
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
        // The first Prompt shows at once as the Provisional Session; before it, the Landing.
        return match window.model.provisional() {
            Some(claim) => crate::landing::provisional(window, claim, kit),
            None => pane.child(crate::landing::view(window, kit, layer)),
        };
    }
    // On its way, and failed to open, the foot keeps the Subagent bar for a Subagent or the composer otherwise.
    let waiting = |pane: El, above: El| {
        pane.child(above.w_full().grow(1.0).min_h(0.0))
            .child(crate::composer::session_foot(window, styles))
    };
    if let Some(error) = open.opening_error() {
        let departed = open
            .route()
            .is_some_and(|route| window.model.has_departed(route));
        return waiting(pane, failed_to_open(error, departed, kit));
    }
    // Its Title is the band's, which heads the main view.
    let (Some(reference), Some(snapshot)) = (open.reference(), open.snapshot()) else {
        if let Some(message) = open.waiting_for_remote_message() {
            return waiting(
                pane,
                col().center().px(INSET).child(
                    text(message)
                        .key("opening-waiting-remote")
                        .font(kit.ty.body)
                        .color(kit.c.text_muted)
                        .wrap(),
                ),
            );
        }
        // On its way: blank for its quiet time, then saying so.
        if open.loading() == OpeningLoading::Said {
            return waiting(
                pane,
                col().center().child(
                    text(LOADING)
                        .key("opening-loading")
                        .font(kit.ty.body)
                        .color(kit.c.text_muted),
                ),
            );
        }
        return waiting(pane, el());
    };
    let drawing = Rc::new(Drawing {
        kit: kit.clone(),
        markdown: styles.markdown.clone(),
        reasoning_markdown: styles.reasoning_markdown.clone(),
        syntax: styles.syntax,
        ansi: styles.ansi,
        workspace: snapshot.session.execution_directory.path.clone(),
        origin: reference.origin.clone(),
        session: reference.clone(),
        pairings: window.model.pairings(),
        version,
    });
    pane.child(transcript(window, reference, drawing, version))
        .child(crate::composer::session_foot(window, styles))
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
            // The composer stands beneath, and keeps the keys.
            .preserve_focus_on_press(true)
    } else {
        Button::new(TRY_AGAIN)
            .variant(ButtonVariant::Contrast)
            .on_press(Window::open_again)
            .build(kit)
            .key("opening-retry")
            // The composer stands beneath, and keeps the keys.
            .preserve_focus_on_press(true)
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

/// The Transcript: the rows the model keeps, each built only in view and kept while its revision stands, and the
/// Working Indicator outside the virtual rows so it stays mounted while reading back.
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
    let selected_stop = window
        .transcript_focus
        .active_key(session)
        .map(str::to_owned)
        .or_else(|| nav::latest_stop_key(window));
    let viewport = viewport_key(session);
    let indicator = window.model.working_indicator().map(|indicator| {
        let model_name = indicator.model.as_ref().map(|(provider, model)| {
            window.model.model_picker().actual_model_display_name_on(
                &session.origin,
                Some(provider),
                model,
            )
        });
        working_indicator_row(
            &indicator,
            model_name,
            window.session_clock.now(),
            None,
            window.model.has_subagents_to_browse(),
            Some((
                session,
                selected_stop.as_deref() == Some(WORKING_INDICATOR),
                count,
            )),
            window.platform,
            &drawing.kit,
        )
    });
    let total_count = count + usize::from(indicator.is_some());
    let delegations = drawing.spawn_places(window).fingerprint(
        window
            .model
            .open()
            .snapshot()
            .map(|snapshot| snapshot.activities.as_slice())
            .unwrap_or_default(),
    );
    let row_drawing = Rc::clone(&drawing);
    let rows = col()
        .role("none")
        .growth(GrowthSpec {
            edge: rune::edge::FAST_FEATHER,
            ..GrowthSpec::default()
        })
        // One drag crosses every Message: the list is the one selection, and each Message's Markdown clears its own.
        .selection_group(true)
        .virtual_rows(
            count,
            ROW_ESTIMATE,
            move |window: &Window, at| {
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
                let row_selected = selected_stop
                    .as_deref()
                    .filter(|target| nav::row_contains_stop(window, at, &key, fold_run, target))
                    .map(str::to_owned);
                let row_place = (at + 1, total_count);
                let build = || {
                    window
                        .model
                        .read_transcript_row(at, |units| {
                            if fold_run {
                                fold_run_row(
                                    &key,
                                    units,
                                    &row_drawing,
                                    window,
                                    row_selected.as_deref(),
                                )
                            } else {
                                drawn_row(
                                    &key,
                                    units,
                                    &row_drawing,
                                    window,
                                    row_selected.as_deref(),
                                    row_place,
                                )
                            }
                        })
                        .unwrap_or_else(el)
                };
                if window.row_has_inline_diff(at) {
                    build()
                } else {
                    let subagent_interventions = window
                        .model
                        .subagent_intervention_counts()
                        .map(|c| (c.approvals, c.questionnaires));
                    let pictures_rev = window
                        .row_has_pictures(at)
                        .then(|| window.pictures.revision());
                    let visuals_rev = window
                        .row_has_visuals(at)
                        .then(|| (window.visuals.revision(), window.viewport[1].round() as u32));
                    let mermaid_digest = window.row_mermaid_digest(at, &row_drawing.session);
                    let catalog_revision = window.model.model_picker().catalog_revision();
                    let copied_block = window.markdown_copy.active_in(&key);
                    memo(
                        key.clone(),
                        (
                            row.revision,
                            version,
                            subagent_interventions,
                            pictures_rev,
                            visuals_rev,
                            mermaid_digest,
                            catalog_revision,
                            row_selected.clone(),
                            row_place,
                            delegations,
                            copied_block,
                        ),
                        build,
                    )
                }
            },
        )
        .on_visible_rows(|window: &mut Window, range| window.note_visible_rows(range))
        .virtual_rows_version(keys_version)
        .virtual_rows_append_only();
    // The list owns both the scrolling rows and the one permanently mounted indicator,
    // so arrow keys and assistive technology still reach it last.
    foot::view(window, &viewport, rows, indicator, &drawing.kit)
        .key("transcript-list")
        .role("list")
        .label("Transcript")
        .focus_group()
        // A press on a row, or on the space between, leaves the keys in the composer (or Subagent bar).
        .preserve_focus_on_press(true)
        .on_press(|window: &mut Window, tx: &mut Tx| window.focus_main_foot(tx))
        .on_focus_within_change(|window: &mut Window, within: bool, tx| {
            if within {
                window.surface_entered_from_view(FocusedSurface::Transcript);
            } else if !(window.transcript_focus.is_navigating() && tx.focused().is_none()) {
                if !window.model.command_palette().is_open() && !window.popup_open() {
                    window.transcript_focus.clear();
                }
                window.surface_left_from_view(FocusedSurface::Transcript);
            }
        })
        .on_key(nav::handle_key)
        // A selection made here is the latest, over one in the composer.
        .on_selection_change(|window: &mut Window, change, _| {
            if change.selection().is_some() {
                window.transcript_selected();
            }
        })
}

/// Carry the presence of the Subagents button with its row so sizing Latest never walks the tree again.
pub(crate) struct IndicatorLine {
    row: El,
    has_subagents: bool,
}

/// The Working Indicator at the foot of the Transcript: the Spinner, which kind of work is under way, what a Monitoring
/// Session waits on, the Model working in the Turn under way, how long it has been under way, and any held interrupt
/// note. It names the Model its Provider says works, where it says one, and never the Agent Selection, so changing
/// that while the Turn works leaves it as it was. Its words are read where a screen reader lands on it, and never
/// spoken by themselves.
pub(crate) fn working_indicator(
    indicator: &WorkingIndicator,
    now: SessionTimestamp,
    interrupting: Option<String>,
    k: &Kit,
) -> IndicatorLine {
    working_indicator_row(
        indicator,
        None,
        now,
        interrupting,
        false,
        None,
        crate::platform::Platform::current(),
        k,
    )
}

#[allow(clippy::too_many_arguments)]
fn working_indicator_row(
    indicator: &WorkingIndicator,
    model_name: Option<String>,
    now: SessionTimestamp,
    interrupting: Option<String>,
    show_subagents: bool,
    transcript_row: Option<(&SessionReference, bool, usize)>,
    platform: crate::platform::Platform,
    k: &Kit,
) -> IndicatorLine {
    let c = &k.c;
    let stilled = indicator.is_stilled();
    let mut said = Vec::new();
    // While stilled, `indicator.label()` already weaves `watching` before `"when <remote> last answered"`.
    if !stilled && let Some(watching) = &indicator.watching {
        said.push(watching.clone());
    }
    if let Some(model_name) = model_name {
        said.push(model_name);
    } else if let Some(model) = indicator.working_model() {
        said.push(model_named(model).to_owned());
    }
    let mut keep_tail = 0;
    if let Some(since) = indicator.since {
        let elapsed = working_elapsed(since, now);
        // Preserve the separator and clock at the end when a long model or watch name is cut.
        if !said.is_empty() {
            keep_tail = " · ".chars().count() + elapsed.chars().count();
        }
        said.push(elapsed);
    }
    if let Some(interrupting) = interrupting {
        said.push(interrupting);
    }
    let label = indicator.label();
    let mut spoken = vec![label.clone().into_owned()];
    spoken.extend(said.iter().cloned());
    let indicator_mark = if stilled {
        crate::unreachable::stilled_dot(8.0, k).key(format!("{WORKING_INDICATOR}-stilled-mark"))
    } else {
        mark(WorkStanding::Running, k).0
    };
    let label_color = if stilled {
        c.text_muted
    } else {
        theme::role(k, StatusRole::Info)
    };
    // Only a stilled label can contain an arbitrary remote name. Keep ordinary labels
    // whole and let model names yield to the clock and actions.
    let state = text(label.into_owned())
        .key(format!("{WORKING_INDICATOR}-label"))
        .font(k.ty.ui_medium)
        .color(label_color);
    let mut line = row()
        .key(WORKING_INDICATOR)
        .w_full()
        .max_w(COLUMN)
        .min_w(0.0)
        .h(MARKER_HEIGHT)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.sm)
        .label(spoken.join(", "))
        .child(indicator_mark)
        .child(if stilled { state.truncate() } else { state });
    line = if let Some((session, is_selected, row_count)) = transcript_row {
        focusable_row(
            line.role("listitem")
                .position_in_set(row_count + 1, row_count + 1),
            WORKING_INDICATOR,
            session,
            is_selected,
            k,
        )
    } else {
        line.role("group")
    };
    if !said.is_empty() {
        let detail = text(said.join(" · "))
            .key(format!("{WORKING_INDICATOR}-detail"))
            .font(k.ty.ui)
            .color(c.text_muted);
        line = line.child(if indicator.since.is_some() && said.len() == 1 {
            detail
        } else {
            detail.truncate_middle_with(rune::text::MiddleTruncate::tail(keep_tail))
        });
    }
    if show_subagents {
        let down_hint = crate::chords::format_chord(
            platform,
            crate::chords::bare_chord(shaman_client_model::chord::Key::Down),
        );
        line = line.child(el().grow(1.0)).child(
            Button::new(crate::subagent::SUBAGENTS_LABEL)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .label_with(crate::chords::button_label_with_key(
                    crate::subagent::SUBAGENTS_LABEL,
                    down_hint,
                ))
                .on_press(|window: &mut Window| {
                    if window.model.subagent_picker().is_open() {
                        window.close_subagent_picker();
                    } else {
                        window.open_subagent_picker();
                    }
                })
                .build(k)
                .key(WORKING_INDICATOR_SUBAGENTS)
                .tab_index(-1)
                .preserve_focus_on_press(true),
        );
    }
    IndicatorLine {
        row: line,
        has_subagents: show_subagents,
    }
}

/// Marks a Transcript row (or Turn Fold marker) as a keyboard-roving stop inside the Transcript's
/// `focus_group`, keeping pointer clicks from stealing focus from the composer.
fn focusable_row(
    el: El,
    focus_key: &str,
    session: &SessionReference,
    is_selected: bool,
    k: &Kit,
) -> El {
    let focus_key = focus_key.to_owned();
    let session = session.clone();
    el.focusable(true)
        .keyboard_focus_only()
        .focus_selected(is_selected)
        .focus_fill(k.c.hover)
        .on_focus_change(move |window: &mut Window, focused: bool, _| {
            if focused {
                window
                    .transcript_focus
                    .note_focused(session.clone(), focus_key.clone());
            }
        })
}

/// Truncates `text` cleanly at a UTF-8 boundary of at most `max_bytes` bytes (Rune's accessible
/// name cap, spec E16).
fn cap_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end().to_owned()
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Accessible name for a Prompt row (spec E16): `"You"`, its text, then `"N attachments"` where it
/// has them.
fn prompt_spoken(said: &str, attachments: usize, pending: bool) -> String {
    let prefix = if pending {
        "You, not yet delivered"
    } else {
        "You"
    };
    let suffix = match attachments {
        0 => None,
        1 => Some(", 1 attachment".to_owned()),
        many => Some(format!(", {many} attachments")),
    };
    let body = collapse_whitespace(said);
    let suffix_str = suffix.as_deref().unwrap_or("");
    if body.is_empty() {
        return format!("{prefix}{suffix_str}");
    }
    let budget = A11Y_NAME_MAX.saturating_sub(prefix.len() + 2 + suffix_str.len());
    let body = cap_bytes(&body, budget);
    if body.is_empty() {
        format!("{prefix}{suffix_str}")
    } else {
        format!("{prefix}, {body}{suffix_str}")
    }
}

/// Accessible name for an Agent Message row (spec E16): the Agent's name, as the catalog of `origin`, the Server the
/// Session lives on, names it, then its text, capped at Rune's 400 bytes (past which a screen reader steps into the
/// row's Markdown children).
fn agent_message_spoken(message: &Message, origin: &Origin, window: &Window) -> String {
    let picker = window.model.model_picker();
    let agent_name = if let Some(attribution) = &message.model {
        picker.actual_model_display_name_on(
            origin,
            Some(&attribution.provider),
            &attribution.actual,
        )
    } else if let Some(selection) = window
        .model
        .open()
        .snapshot()
        .and_then(|snapshot| snapshot.session.agent_selection.as_ref())
    {
        picker.model_display_name_on(origin, &selection.provider, &selection.model)
    } else {
        "Agent".to_owned()
    };
    let body = collapse_whitespace(&message.content);
    if body.is_empty() {
        return cap_bytes(&agent_name, A11Y_NAME_MAX);
    }
    cap_bytes(&format!("{agent_name}, {body}"), A11Y_NAME_MAX)
}

/// One row of the Transcript, keyed `key`, drawing `units`: a Turn Fold and what it opens onto, or one unit. A
/// secondary press anywhere in it opens the menu a selection or a link offers.
fn drawn_row(
    key: &str,
    units: &[TranscriptUnit<'_>],
    drawing: &Drawing,
    window: &Window,
    selected: Option<&str>,
    row_place: (usize, usize),
) -> El {
    let row = match units {
        [TranscriptUnit::TurnFold(marker), work @ ..] => {
            turn_fold(key, marker, work, drawing, window, selected)
        }
        // Keep growth-row `.streaming(false)` even while `Markdown::streaming(true)` parses a live
        // Message: Rune's `.streaming(true)` withholds up to 82% of an unfilled final line via
        // `stream_height_lag`, which leaves `FAST_FEATHER`'s clip and bottom fade cutting across
        // the last line whenever streaming pauses or a Provider leaves a Message open while
        // working. Without it, newly wrapped lines still glide in under `FAST_FEATHER` and settle
        // cleanly at full unclipped height.
        [unit, ..] => drawn_unit(key, key, unit, drawing, window, selected, row_place),
        [] => el(),
    };
    // Because `"rows"` is omitted from the accessibility tree (`role("none")`) under the
    // `"Transcript"` `"list"`, declaring `position_in_set` on each top-level row propagates the
    // unified `setSize` onto the `"Transcript"` list container and omits per-item `setSize`.
    row.position_in_set(row_place.0, row_place.1)
        .py(6.0)
        .on_secondary_press(|window: &mut Window, press, tx| window.offer_copy(press, None, tx))
}

/// A run of a Turn Fold's work after the first, keyed `key`: a row there while the fold is, open or shut, after what
/// the fold keeps outside it that broke the work (a steer, a Route, the answer). While the fold stands open it holds
/// the run beside the fold's rule; while it stands shut it holds nothing and stands at no height. It glides open and
/// shut on the fold's spring, as the fold's own row does.
fn fold_run_row(
    key: &str,
    units: &[TranscriptUnit<'_>],
    drawing: &Drawing,
    window: &Window,
    selected: Option<&str>,
) -> El {
    let mut run = col().key(key.to_owned()).role("none").w_full().min_w(0.0);
    if !units.is_empty() {
        run = run
            .pb(6.0)
            .child(disclosed(key, units, drawing, window, selected))
            .on_secondary_press(|window: &mut Window, press, tx| {
                window.offer_copy(press, None, tx)
            });
    }
    run.fold_glide(FOLD_GLIDE)
}

/// The work an open Turn Fold discloses in one of its rows, beside a rule down its leading edge.
fn disclosed(
    memo_key: &str,
    units: &[TranscriptUnit<'_>],
    drawing: &Drawing,
    window: &Window,
    selected: Option<&str>,
) -> El {
    let total = units.len();
    let mut opened = col()
        .role("list")
        .label("Turn work")
        .w_full()
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0);
    for (index, unit) in units.iter().enumerate() {
        let unit = match unit {
            TranscriptUnit::TurnMember(inner) => inner.as_ref(),
            other => other,
        };
        let place = (index + 1, total);
        let item = drawn_unit(
            memo_key,
            &unit.key().to_string(),
            unit,
            drawing,
            window,
            selected,
            place,
        )
        .position_in_set(place.0, place.1);
        opened = opened.child(item);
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
fn turn_fold(
    key: &str,
    marker: &TurnMarker,
    work: &[TranscriptUnit<'_>],
    drawing: &Drawing,
    window: &Window,
    selected: Option<&str>,
) -> El {
    let k = &drawing.kit;
    let c = &k.c;
    let open = !marker.folded;
    let marker_key = marker_key(key);
    let turn_id = marker.turn_id;
    let pressed = marker_key.clone();
    let spoken = marker.spoken();
    let counts = marker.counts();
    let head = focusable_row(
        k.interactive(
            row()
                .key(marker_key.clone())
                .w_full()
                .h(MARKER_HEIGHT)
                .px(6.0)
                .gap(8.0)
                .center_y()
                .radius(k.radius.sm)
                .child(chevron(open, k))
                .child(
                    text(marker.label())
                        .truncate()
                        .min_w(0.0)
                        .key(text_key(&marker_key))
                        .font(k.ty.small_medium)
                        .color(c.text_muted),
                )
                .children((!counts.is_empty()).then(|| {
                    text(counts.join(" · "))
                        .key(format!("{marker_key}-counts"))
                        .font(k.ty.small)
                        .color(c.text_faint)
                }))
                .child(el().grow(1.0).h(1.0).fill(c.border_muted)),
        )
        .role("button")
        .label(spoken.clone())
        .expanded(open)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            tx.keep_on_screen(pressed.clone());
            window.toggle_turn(turn_id);
        })
        // A press opens or shuts it and leaves the keys in the composer.
        .preserve_focus_on_press(true),
        &marker_key,
        &drawing.session,
        selected == Some(marker_key.as_str()),
        k,
    );
    let mut fold = col()
        .key(key.to_owned())
        .role("listitem")
        .label(spoken)
        .expanded(open)
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(head);
    // The model keeps in the fold's row only the units it disclosed before the first it keeps outside it.
    if open && !work.is_empty() {
        fold = fold.child(disclosed(key, work, drawing, window, selected));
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
/// line. `memo_key` is the outer memoized row holding this unit (equal to `key` except inside a Turn Fold).
fn drawn_unit(
    memo_key: &str,
    key: &str,
    unit: &TranscriptUnit<'_>,
    drawing: &Drawing,
    window: &Window,
    selected: Option<&str>,
    place: (usize, usize),
) -> El {
    let k = &drawing.kit;
    let is_selected = selected == Some(key);
    let unit_el = col().key(key.to_owned()).w_full().min_w(0.0);
    match unit {
        TranscriptUnit::Message(message, _) if message.role == MessageRole::User => {
            let spoken = prompt_spoken(&message.content, message.attachments.len(), false);
            focusable_row(
                unit_el
                    .role("listitem")
                    .label(spoken)
                    .radius(k.radius.md)
                    .child(prompt_with_attachments(
                        key,
                        &message.content,
                        &TextBindings::from_message(message),
                        &message.attachments,
                        Some(message.id),
                        &drawing.origin,
                        k,
                        false,
                        window,
                    )),
                key,
                &drawing.session,
                is_selected,
                k,
            )
        }
        TranscriptUnit::Message(message, _) => {
            let picker = window.model.model_picker();
            let heading = (!message.content.is_empty() || message.truncated)
                .then_some(message.model.as_ref())
                .flatten()
                .and_then(|attribution| {
                    let selected = picker.model_display_name_on(
                        &drawing.origin,
                        &attribution.provider,
                        &attribution.selected,
                    );
                    let actual = picker.actual_model_display_name_on(
                        &drawing.origin,
                        Some(&attribution.provider),
                        &attribution.actual,
                    );
                    (selected != actual).then(|| format!("{selected} · {actual}"))
                });
            let spoken = agent_message_spoken(message, &drawing.origin, window);
            let mut body = markdown_focus_listitem(key, spoken, drawing, selected, place).gap(4.0);
            if let Some(heading) = heading {
                body = body.child(
                    text(heading)
                        .key(format!("{key}-model"))
                        .font(k.ty.small)
                        .color(k.c.text_muted),
                );
            }
            body.child(crate::pictures::markdown::agent_message_view(
                key,
                message,
                &drawing.session,
                selected,
                drawing.origin.clone(),
                &drawing.markdown,
                crate::markdown_copy::CopyFrames {
                    memo_key,
                    owner: key,
                    active: window.markdown_copy.active_for_owner(key),
                    focusable: false,
                    style_version: drawing.version,
                    kit: k,
                },
                &drawing.syntax,
                window,
            ))
        }
        TranscriptUnit::Provisional(pending) => {
            let spoken =
                prompt_spoken(&pending.prompt.text, pending.prompt.attachments.len(), true);
            focusable_row(
                unit_el
                    .role("listitem")
                    .label(spoken)
                    .radius(k.radius.md)
                    .child(prompt_with_attachments(
                        key,
                        &pending.prompt.text,
                        &TextBindings::from_prompt(&pending.prompt),
                        &pending.prompt.attachments,
                        None,
                        &drawing.origin,
                        k,
                        true,
                        window,
                    )),
                key,
                &drawing.session,
                is_selected,
                k,
            )
        }
        TranscriptUnit::Group {
            kind,
            members,
            expanded,
        } => group(key, *kind, members, *expanded, drawing, is_selected),
        TranscriptUnit::Activity(activity) if matches!(activity, Activity::Reasoning { .. }) => {
            reasoning_row(memo_key, key, activity, drawing, window, selected, place)
        }
        TranscriptUnit::Activity(activity) => {
            let (body, spoken, expanded) = activity_row(key, activity, drawing, window);
            let mut item = unit_el
                .role("listitem")
                .label(spoken)
                .radius(k.radius.sm)
                .child(body);
            if let Some(open) = expanded {
                item = item.expanded(open);
            }
            focusable_row(item, key, &drawing.session, is_selected, k)
        }
        // A member stands under its Group's marker, in from it.
        TranscriptUnit::GroupMember(activity) => {
            let (body, spoken, expanded) = activity_row(key, activity, drawing, window);
            let mut item = unit_el
                .role("listitem")
                .label(spoken)
                .radius(k.radius.sm)
                .pl(MEMBER_INDENT)
                .child(body);
            if let Some(open) = expanded {
                item = item.expanded(open);
            }
            focusable_row(item, key, &drawing.session, is_selected, k)
        }
        TranscriptUnit::TurnMember(inner) => {
            drawn_unit(memo_key, key, inner, drawing, window, selected, place)
        }
        // A Turn Fold heads its own row, never one inside another's.
        TranscriptUnit::TurnFold(marker) => turn_fold(key, marker, &[], drawing, window, selected),
        TranscriptUnit::UnplacedVisual { visual, .. } => {
            let card_key = crate::visuals::inline_card_key(key, 0);
            let expand_key = crate::visuals::inline_expand_key(key, 0);
            let spoken = format!("Visual, {}, {}", visual.title, visual.description);
            focusable_row(
                unit_el
                    .role("listitem")
                    .label(spoken)
                    .radius(k.radius.lg)
                    .child(crate::visuals::inline_card(
                        &card_key,
                        &expand_key,
                        &drawing.session,
                        visual,
                        &visual.title,
                        k,
                        window,
                    )),
                key,
                &drawing.session,
                is_selected,
                k,
            )
        }
    }
}

/// A Prompt carrying Attachment thumbnails (220 pt wide alone, 116 pt among
/// others, cropped to fill) inside its bubble, `said` drawn with the pills
/// `bindings` stand in it as.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prompt_with_attachments(
    key: &str,
    said: &str,
    bindings: &TextBindings,
    attachments: &[AttachmentBinding],
    message_id: Option<MessageId>,
    origin: &Origin,
    k: &Kit,
    pending: bool,
    window: &Window,
) -> El {
    let strip = (!attachments.is_empty()).then(|| {
        let snapshot = window.model.open().snapshot();
        let drafts = window.model.drafts();
        let specs: Vec<crate::pictures::markdown::TileSpec<'_>> = attachments
            .iter()
            .enumerate()
            .map(|(index, binding)| {
                let descriptor = snapshot
                    .and_then(|snap| snap.attachment(&binding.attachment_id))
                    .or_else(|| drafts.uploaded_attachment(&binding.attachment_id));
                crate::pictures::markdown::TileSpec {
                    key: crate::pictures::attachment_tile_key(key, index),
                    name: attachment_name(&binding.label),
                    descriptor,
                    source: message_id
                        .map(|message_id| PictureSource::PromptAttachment { message_id, index }),
                }
            })
            .collect();
        crate::pictures::markdown::tiles_row(&specs, origin.clone(), k, window)
    });
    let words = prompt_words(key, said, bindings, origin, k, pending, window);
    prompt_bubble(words, attachments.len(), strip, k, pending)
}

fn pilled_spans<'a>(
    said: &'a str,
    bindings: &'a TextBindings,
) -> impl Iterator<Item = &'a shaman_client_model::text_binding::TextBinding> {
    bindings
        .recognized_in(said)
        .filter(|binding| !matches!(binding.kind, BindingKind::Paste(_)))
}

/// Author the selectable text with the destinations, letting Rune display each
/// shorter label in place. Even a drag across several rows then copies full URLs.
fn prompt_words(
    key: &str,
    said: &str,
    bindings: &TextBindings,
    origin: &Origin,
    k: &Kit,
    pending: bool,
    window: &Window,
) -> El {
    let mut labels = Vec::new();
    let mut source = String::with_capacity(said.len());
    let mut pills = Vec::new();
    let mut references = Vec::new();
    let mut offset = 0;
    for binding in pilled_spans(said, bindings) {
        let span = &binding.span;
        let Some(before) = said.get(offset..span.start) else {
            continue;
        };
        source.push_str(before);
        let start = source.len();
        let written = &said[span.clone()];
        let mut style = crate::composer::bound_pill(k);
        if let BindingKind::Reference(target) = &binding.kind {
            source.push_str(&target.url);
            references.push((start..source.len(), written, target));
            style = style.icon(crate::composer::reference_icon(target));
        } else {
            source.push_str(written);
            if binding.kind == BindingKind::ModelMention
                && let Some(label) = window.model.model_mention_label(written)
            {
                labels.push((start..source.len(), label));
            }
        }
        pills.push((start..source.len(), style));
        offset = span.end;
    }
    source.push_str(&said[offset..]);
    let font = if labels.is_empty() {
        k.ty.body
    } else {
        k.ty.body.family(crate::icons::WITH_SYMBOLS)
    };
    let mut words = text(source)
        .key(text_key(key))
        .font(font)
        .replace_ranges(labels)
        .color(if pending {
            k.c.text_muted
        } else {
            k.c.text_base
        })
        .pills(pills)
        .selectable(true)
        .wrap()
        .min_w(0.0);
    if references.is_empty() {
        return words;
    }
    let mut destinations = std::collections::HashMap::new();
    for (range, label, target) in references {
        destinations.insert(target.url.clone(), target.clone());
        words = words
            .replace_range(range.clone(), label)
            .link(crate::composer::reference_link(range, target));
    }
    let origin = origin.clone();
    words
        .preserve_focus_on_press(true)
        .on_link(move |window: &mut Window, url, tx| {
            if let Some(target) = destinations.get(url)
                && let Some(at) = window.model.reference_reader(&origin, target)
            {
                window.show_linked_issue(at, tx);
            } else if let Some(url) = shaman_client_model::issues::plain::web_url(url) {
                window.services.links.open(tx, url);
            }
        })
        .on_link_secondary(|window: &mut Window, url, press, tx| {
            window.offer_copy(press, Some(url.to_owned()), tx);
        })
}

fn prompt_bubble(
    words: El,
    attachments: usize,
    thumbnails: Option<El>,
    k: &Kit,
    pending: bool,
) -> El {
    let mut bubble = col()
        .max_w(BUBBLE)
        .shrink()
        .min_w(0.0)
        .gap(8.0)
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
    bubble = bubble.child(words);
    if let Some(thumbnails) = thumbnails {
        bubble = bubble.child(thumbnails);
    }
    row().w_full().min_w(0.0).justify_end().child(bubble)
}

/// A Group, keyed `key`: its marker, and while it stands open its members, each a unit the model plans after it.
fn group(
    key: &str,
    kind: GroupableKind,
    members: &[&Activity],
    expanded: bool,
    drawing: &Drawing,
    is_selected: bool,
) -> El {
    let k = &drawing.kit;
    let group_id = members[0].id();
    let (lead, shown, spoken) = match kind {
        GroupableKind::Work => work_marker(members, drawing),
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
        .label(spoken.clone())
        .expanded(expanded)
        .on_press(move |window: &mut Window, tx: &mut Tx| {
            tx.keep_on_screen(pressed.clone());
            window.press_group(group_id, !expanded);
        })
        // A press opens or shuts it and leaves the keys in the composer.
        .preserve_focus_on_press(true);
    let drawn = col()
        .key(key.to_owned())
        .role("listitem")
        .label(spoken)
        .expanded(expanded)
        .radius(k.radius.sm)
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .child(head);
    focusable_row(drawn, key, &drawing.session, is_selected, k)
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
        (Some(_), _) => mark(WorkStanding::Running, k).0,
        (None, worst) => mark(WorkStanding::settled(worst), k).0,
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
                    .color(mark(WorkStanding::Short(way), k).1),
            );
            spoken.push(count);
        }
    }
    (lead, shown, spoken.join(", "))
}

/// The mark how a piece of work stands is drawn as, and the colour it is drawn in, the role the model maps it to
/// painted from the theme: the one place a standing becomes a glyph and a colour. Running, the Spinner; done, the
/// tick; settled short, the cross of a stop or a failure.
pub(crate) fn mark(standing: WorkStanding, k: &Kit) -> (El, rune::Color) {
    let tint = theme::role(k, standing.role());
    let glyph = match standing {
        WorkStanding::Running => {
            return (Spinner::new().size(12.0).color(tint).build(k), tint);
        }
        WorkStanding::Done => k.glyph.check,
        WorkStanding::Short(CutShort::Stopped) => k.glyph.close,
        WorkStanding::Short(CutShort::Failed) => k.glyph.circle_x,
    };
    (icon(glyph, 12.0).color(tint), tint)
}

/// Wraps a Markdown-bearing Transcript row (`Message` or inline `Reasoning`) in a `listitem` with
/// a sibling roving focus stop so Tab crosses the Transcript in one stop even when the Markdown
/// holds focusable links.
// Workaround over Rune at rev `07bf8c5`: `rune_kit::Markdown` calls `El::link`, which sets
// `focus.enabled = true`, and Rune's `focus_group()` stops ascending at the first focusable
// ancestor (`takes_focus`). Keeping the outer `listitem` non-focusable and placing the full-bounds
// roving keyboard stop as a sibling before the Markdown body keeps both this stop and every
// Markdown link inside the Transcript's single `focus_group()`, so `tab_order()` crosses the
// Transcript in strictly one Tab stop in every direction while preserving full row bounds,
// `focus_fill`, and `position_in_set` on the focused node; direct `listitem` focus (and stepping
// into child links) waits on upstream Rune letting `Markdown` opt links out of Tab order or
// letting a `focus_group` absorb focusable descendants.
fn markdown_focus_listitem(
    key: &str,
    spoken: String,
    drawing: &Drawing,
    selected: Option<&str>,
    place: (usize, usize),
) -> El {
    let k = &drawing.kit;
    let focus_key = message_focus_key(key);
    let stop_selected = selected == Some(focus_key.as_str());
    let focus_stop = focusable_row(
        el().key(focus_key.clone())
            .role("group")
            .label(spoken.clone())
            .position_in_set(place.0, place.1)
            .radius(k.radius.md)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
        &focus_key,
        &drawing.session,
        stop_selected,
        k,
    )
    .no_focus_ring();
    col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .role("listitem")
        .label(spoken)
        .radius(k.radius.md)
        .focus_ring_for(focus_key, 3.0, 0.0, k.c.border_focus)
        .child(focus_stop)
}

/// One Reasoning block rendered inline as dimmed Markdown, led on the left by its Marker: the Spinner while Active,
/// its cut-short glyph if Failed or Interrupted, or the Reasoning icon once Completed.
fn reasoning_row(
    memo_key: &str,
    key: &str,
    activity: &Activity,
    drawing: &Drawing,
    window: &Window,
    selected: Option<&str>,
    place: (usize, usize),
) -> El {
    let Activity::Reasoning {
        status,
        title,
        content,
        content_truncated,
        ..
    } = activity
    else {
        unreachable!("reasoning_row only draws Activity::Reasoning");
    };
    let k = &drawing.kit;
    let c = &k.c;
    let lead = match WorkStanding::of_status(*status) {
        Some(WorkStanding::Running) => mark(WorkStanding::Running, k).0,
        Some(WorkStanding::Short(way)) => mark(WorkStanding::Short(way), k).0,
        None | Some(WorkStanding::Done) => {
            crate::icons::glyph(shaman_icons::activity::REASONING, 13.0, c.icon_muted)
        }
    };
    let heading = reasoning_heading(title.as_deref());
    let has_content = !content.trim().is_empty();
    let mut body = col().grow(1.0).min_w(0.0).gap(4.0);
    if let Some(heading) = heading {
        body = body.child(
            text(heading.to_owned())
                .key(format!("{key}-title"))
                .font(k.ty.body_medium)
                .color(c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    }
    if has_content {
        let streaming = *status == ActivityStatus::Active;
        let md = Markdown::new(content)
            .style(drawing.reasoning_markdown.clone())
            .selectable(true)
            .copy_source(window.copies_markdown_selection())
            .streaming(streaming)
            .on_link_tx(|window: &mut Window, url: &str, tx: &mut Tx| {
                if !shaman_client_model::visuals::is_shaman_visual_uri(url) {
                    window.services.links.open(tx, url);
                }
            })
            .on_link_secondary(|window: &mut Window, url: &str, press, tx: &mut Tx| {
                window.offer_copy(press, Some(url.to_owned()), tx);
            });
        let md = crate::mermaid::apply(
            md,
            content,
            crate::mermaid::MermaidContext {
                scope: crate::mermaid::transcript_scope(&drawing.session, key),
                key_prefix: key,
                index_offset: 0,
                streaming,
                transcript_focus: Some(crate::mermaid::TranscriptFocusContext {
                    session: &drawing.session,
                    selected,
                }),
                markdown_style: &drawing.reasoning_markdown,
                syntax: &drawing.syntax,
                copy_frames: Some(crate::markdown_copy::CopyFrames {
                    memo_key,
                    owner: key,
                    active: window.markdown_copy.active_for_owner(key),
                    focusable: false,
                    style_version: drawing.version,
                    kit: k,
                }),
                kit: k,
            },
            window,
        );
        body = body.child(
            md.build(k)
                .selection_group(false)
                .key(text_key(key))
                .w_full()
                .min_w(0.0),
        );
    } else if heading.is_none() && *status == ActivityStatus::Active && !*content_truncated {
        body = body.child(
            text(REASONING_PLACEHOLDER)
                .key(text_key(key))
                .font(k.ty.body)
                .color(c.text_muted)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    }
    if *content_truncated {
        body = body.child(
            text(REASONING_TRUNCATED)
                .key(format!("{key}-truncated"))
                .font(k.ty.small)
                .color(c.text_faint)
                .selectable(true)
                .wrap()
                .min_w(0.0),
        );
    }
    let spoken = reasoning_header(reasoning_label(*status), title.as_deref());
    let content_row = row()
        .w_full()
        .min_w(0.0)
        .px(6.0)
        .gap(8.0)
        .child(row().h(22.4).center_y().child(lead))
        .child(body);
    markdown_focus_listitem(key, spoken, drawing, selected, place).child(content_row)
}

/// One Activity, keyed by its unit: its line, the glyph of its kind in the colour of how it stands, then what it was,
/// and in words its kind, what it was and how it stands; and where it opens onto anything, what it opens onto in place
/// at the step its Fold stands at, the model's ([`Opening`]). Such a line is a button that says whether it stands open,
/// and pressing it moves the Fold as pressing a TUI row's header does.
fn activity_row(
    key: &str,
    activity: &Activity,
    drawing: &Drawing,
    window: &Window,
) -> (El, String, Option<bool>) {
    let model = &window.model;
    let k = &drawing.kit;
    let c = &k.c;
    let status = activity.status();
    // A line done, or saying nothing of how it stands, is drawn quiet; any other standing in its mark's colour.
    let tint = match activity {
        Activity::Approval {
            outcome,
            follow_up_error,
            ..
        } => {
            if outcome.is_live() {
                theme::role(k, StatusRole::Warning)
            } else if *outcome == shaman_protocol::ApprovalOutcome::DeliveryUncertain
                || follow_up_error.is_some()
            {
                theme::role(k, StatusRole::Error)
            } else {
                c.icon_muted
            }
        }
        Activity::Questionnaire { outcome, .. } => {
            if outcome.is_live() {
                theme::role(k, StatusRole::Warning)
            } else if *outcome == shaman_protocol::QuestionnaireOutcome::DeliveryUncertain {
                theme::role(k, StatusRole::Error)
            } else {
                c.icon_muted
            }
        }
        _ => match WorkStanding::of_activity(activity) {
            None | Some(WorkStanding::Done) => c.icon_muted,
            Some(standing) => mark(standing, k).1,
        },
    };
    let what = activity_line_named(
        activity,
        &drawing.workspace,
        Some((window.model.model_picker(), &drawing.origin)),
    );
    // A delegation names, subdued, where its Subagent was spawned, after its name, where that is not where this Session
    // works.
    let spawned = drawing.spawn_places(window).of(activity);
    let (what, place_span) = match (
        activity,
        spawned.as_ref().and_then(|spawned| spawned.place.as_ref()),
    ) {
        (
            Activity::Subagent {
                name,
                description,
                duration_ms,
                ..
            },
            Some(place),
        ) => {
            let (name, rest) = delegation_words(name, description, *duration_ms);
            let placed = format!(
                "{name}{}{}",
                Separator::Middot.text(),
                place.joined(Separator::Chevron)
            );
            let span = Span::new(name.len(), placed.len()).color(c.text_faint);
            (format!("{placed}{rest}"), Some(span))
        }
        _ => (what, None),
    };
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
    // Whoever answered or declined a Questionnaire on the user's behalf is spoken even when the row is folded.
    if let Activity::Questionnaire {
        outcome,
        author: Some(author),
        ..
    } = activity
    {
        spoken.push(shaman_client_model::questionnaire::author_text(
            *outcome, author,
        ));
    }
    let mut line = row()
        .key(line_key(key))
        .w_full()
        .min_w(0.0)
        .h(MARKER_HEIGHT)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.sm)
        .child(match activity {
            Activity::Subagent { status, .. } => {
                mark(
                    WorkStanding::of_status(*status).unwrap_or(WorkStanding::Done),
                    k,
                )
                .0
            }
            _ => crate::icons::glyph(kind_glyph(activity), 13.0, tint),
        })
        .child(
            rich(what, place_span.into_iter().collect())
                .key(text_key(key))
                .font(k.ty.mono)
                .color(c.text_muted)
                .selectable(true)
                .truncate()
                .min_w(0.0),
        );
    // A Subagent's row in its parent's Transcript opens the Subagent's Session,
    // marks pending Interventions in the words for what waits, and NEVER offers
    // a Stop button (spec E8).
    if let Activity::Subagent { session_id, .. } = activity {
        let waiting = (!model.interventions_are_held())
            .then(|| model.open().snapshot())
            .flatten()
            .map(|snapshot| snapshot.waiting_in_subagent(*session_id))
            .filter(|waiting| !waiting.is_empty());
        if let Some(waiting) = waiting {
            spoken.push(waiting.words().to_owned());
            line = line.child(
                text(waiting.words())
                    .key(subagent_intervention_key(key))
                    .font(k.ty.small_medium)
                    .color(theme::role(k, StatusRole::Warning)),
            );
        }
        let spoken_label = spoken.join(", ");
        // It opens the Subagent where it lives, as this Client reaches it: nowhere, on a Server it holds no Pairing
        // with.
        let target = spawned.and_then(|spawned| spawned.opens(*session_id));
        if let Some(target) = target {
            return (
                col().w_full().min_w(0.0).child(
                    k.interactive(line)
                        .role("button")
                        .label(spoken_label.clone())
                        .preserve_focus_on_press(true)
                        .on_press(move |window: &mut Window, tx: &mut Tx| {
                            window.open_tree_entry(target.clone());
                            window.focus_main_foot(tx);
                        }),
                ),
                spoken_label,
                None,
            );
        }
        return (
            col()
                .w_full()
                .min_w(0.0)
                .child(line.role("group").label(spoken_label.clone())),
            spoken_label,
            None,
        );
    }
    if let Activity::FileChange {
        diff_summary: Some(summary),
        ..
    } = activity
        && model.file_change_can_open(activity)
    {
        let added: u32 = summary
            .files
            .iter()
            .map(shaman_protocol::FileDiffSummary::added)
            .sum();
        let removed: u32 = summary
            .files
            .iter()
            .map(shaman_protocol::FileDiffSummary::removed)
            .sum();
        if added > 0 || removed > 0 {
            line = line.child(diff_sheet::diff_counts(added, removed, k));
        }
    }
    let drawn = col().w_full().min_w(0.0).gap(4.0);
    let step = model.fold_step(activity);
    let can_open = match activity {
        Activity::FileChange { .. } => model.file_change_can_open(activity),
        _ => true,
    };
    let fold = can_open
        .then(|| Opening::disclosure(activity, step))
        .flatten();
    let spoken_label = spoken.join(", ");
    let Some(fold) = fold else {
        let mut drawn = drawn.child(line.role("group").label(spoken_label.clone()));
        // A working File Change or one without a diff shows its paths directly beneath its line when it
        // touched more than one file (a single file's path is already in its line).
        if let Activity::FileChange {
            status, changes, ..
        } = activity
            && changes.len() > 1
        {
            let mut list = col()
                .key(format!("{key}-paths"))
                .w_full()
                .min_w(0.0)
                .pl(OPENED_INDENT)
                .gap(2.0);
            for change in changes {
                let path = ChangedPath::of(change, &drawing.workspace);
                list = list.child(changed_path(&path, *status, k));
            }
            drawn = drawn.child(list);
        }
        return (drawn, spoken_label, None);
    };
    let opening = Opening::of(activity, step);
    let open = opening != Opening::Shut;
    let activity_id = activity.id();
    // One that may not be answered from here is read like any other row.
    let answerable = !model.interventions_are_read_only();
    let pending_approval_id = match activity {
        Activity::Approval { approval, .. }
            if answerable
                && model
                    .open()
                    .snapshot()
                    .is_some_and(|s| s.pending_approvals.contains(&approval.id)) =>
        {
            Some(approval.id)
        }
        _ => None,
    };
    let pending_questionnaire_id = match activity {
        Activity::Questionnaire { questionnaire, .. }
            if answerable
                && model.open().snapshot().is_some_and(|s| {
                    shaman_client_model::questionnaire::is_answerable_in(s, questionnaire.id)
                }) =>
        {
            Some(questionnaire.id)
        }
        _ => None,
    };
    let (line_button, row_expanded) = if let Some(approval_id) = pending_approval_id {
        (
            k.interactive(line)
                .role("button")
                .label(spoken_label.clone())
                .on_press(move |window: &mut Window| {
                    window.open_specific_approval(approval_id);
                }),
            None,
        )
    } else if let Some(questionnaire_id) = pending_questionnaire_id {
        (
            k.interactive(line)
                .role("button")
                .label(spoken_label.clone())
                .on_press(move |window: &mut Window| {
                    window.open_specific_questionnaire(questionnaire_id);
                }),
            None,
        )
    } else {
        (
            k.interactive(line)
                .role("button")
                .label(spoken_label.clone())
                .expanded(open)
                .on_press(move |window: &mut Window| {
                    window.press_activity(activity_id, fold, fold.header_press());
                }),
            Some(open),
        )
    };
    let head = if matches!(activity, Activity::FileChange { .. }) {
        let sheet_button = k
            .interactive(
                row()
                    .h(MARKER_HEIGHT)
                    .px(8.0)
                    .center_y()
                    .radius(k.radius.sm)
                    .child(text("Diff sheet").font(k.ty.small).color(c.text_muted)),
            )
            .key(diff_sheet::sheet_button_key(key))
            .role("button")
            .label(diff_sheet::OPEN_IN_DIFF_SHEET)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window| window.open_diff_sheet(activity_id));
        row()
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .center_y()
            .child(line_button.grow(1.0))
            .child(sheet_button)
    } else if let Some(published) = activity.published_visual() {
        let button_key = crate::visuals::open_button_key(key);
        let return_key = button_key.clone();
        let ctx_return = button_key.clone();
        let session = drawing.session.clone();
        let ctx_session = drawing.session.clone();
        let ctx_published = published.clone();
        let label = format!("Open visual: {}", published.title);
        let open_button = k
            .interactive(
                row()
                    .h(MARKER_HEIGHT)
                    .px(8.0)
                    .center_y()
                    .radius(k.radius.sm)
                    .child(text("Open visual").font(k.ty.small).color(c.text_muted)),
            )
            .key(button_key)
            .role("button")
            .label(label)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.dispatch_visual_open(
                    session.clone(),
                    published.clone(),
                    Some(return_key.clone()),
                    tx,
                );
            })
            .on_secondary_press(move |window: &mut Window, press, tx: &mut Tx| {
                window.open_visual_menu(
                    tx,
                    press,
                    crate::visuals::VisualMenuTarget {
                        session: ctx_session.clone(),
                        visual: ctx_published.clone(),
                        card_key: None,
                        returns_to: Some(ctx_return.clone()),
                        in_viewer: false,
                    },
                );
            });
        row()
            .w_full()
            .min_w(0.0)
            .gap(4.0)
            .center_y()
            .child(line_button.grow(1.0))
            .child(open_button)
    } else {
        line_button
    };
    let mut drawn = drawn.child(head);
    // Whoever answered or declined a Questionnaire on the user's behalf is named beneath its row,
    // folded or not, so its Answer is never mistaken for the user's (matching the TUI).
    if let Activity::Questionnaire {
        outcome,
        author: Some(author),
        ..
    } = activity
    {
        drawn = drawn.child(
            el().w_full().min_w(0.0).pl(OPENED_INDENT).child(
                text(shaman_client_model::questionnaire::author_text(
                    *outcome, author,
                ))
                .key(format!("{key}-author"))
                .font(k.ty.small)
                .color(c.text_faint)
                .wrap()
                .min_w(0.0),
            ),
        );
    }
    let body = match opened(key, &opening, activity, fold, drawing, window) {
        Some(opened) => drawn.child(opened),
        None => drawn,
    };
    (body, spoken_label, row_expanded)
}

/// What the Activity keyed `key` opens onto, under its line, while it stands open.
fn opened(
    key: &str,
    opening: &Opening<'_>,
    activity: &Activity,
    fold: FoldDisclosure,
    drawing: &Drawing,
    window: &Window,
) -> Option<El> {
    let activity_id = activity.id();
    let k = &drawing.kit;
    let c = &k.c;
    let opened = col()
        .key(opened_key(key))
        .w_full()
        .min_w(0.0)
        .pl(OPENED_INDENT)
        .pb(4.0)
        .gap(4.0);
    let block = || {
        col()
            .w_full()
            .min_w(0.0)
            .padding(10.0)
            .gap(4.0)
            .radius(k.radius.md)
            .fill(c.layer_01)
            .border(1.0, c.border_muted)
    };
    let code = |content: String, spans: Vec<Span>, color: rune::Color| {
        el().w_full().min_w(0.0).scroll_x().child(
            rich(content, spans)
                .key(text_key(&opened_key(key)))
                .font(k.ty.mono)
                .color(color)
                .nowrap()
                .selectable(true),
        )
    };
    Some(match opening {
        Opening::Shut => return None,
        Opening::Output(output) => {
            let mut opened = opened;
            if !output.output.is_empty() || output.truncated {
                let shown = output.shown();
                let mut shown_block = block();
                if shown.hidden > 0 {
                    shown_block = shown_block.child(
                        text(format!("… {}", earlier_lines(shown.hidden)))
                            .key(format!("{key}-earlier"))
                            .font(k.ty.small)
                            .color(c.text_faint),
                    );
                }
                let (content, spans) = painted(&shown.lines, drawing);
                shown_block = shown_block.child(code(content, spans, c.text_muted));
                if output.truncated {
                    shown_block = shown_block
                        .child(text(OUTPUT_TRUNCATED).font(k.ty.small).color(c.text_faint));
                }
                opened = opened.child(shown_block);
                let all = shown.hidden + shown.lines.len();
                if let Some(more) = show_all(key, all, shown.hidden, activity_id, fold, k) {
                    opened = opened.child(more);
                }
            }
            if let Some(pictures) = crate::pictures::tool_call::view_under_row(
                key,
                activity,
                &drawing.origin,
                k,
                window,
            ) {
                opened = opened.child(pictures);
            }
            opened
        }
        Opening::FileRead(read) => {
            let (content, spans) = highlighted(read, drawing);
            let mut lines = row().w_full().min_w(0.0).gap(12.0);
            // The numbers the read gave its lines stand in a gutter of their own, outside what is highlighted.
            if let Some(gutter) = read.gutter() {
                lines = lines.child(
                    text(gutter)
                        .key(format!("{key}-gutter"))
                        .font(k.ty.mono)
                        .color(c.text_faint)
                        .nowrap(),
                );
            }
            let mut code_block = block().child(lines.child(code(content, spans, c.text_base)));
            if read.truncated {
                code_block =
                    code_block.child(text(OUTPUT_TRUNCATED).font(k.ty.small).color(c.text_faint));
            }
            let mut opened = opened.child(code_block);
            if let Some(pictures) = crate::pictures::tool_call::view_under_row(
                key,
                activity,
                &drawing.origin,
                k,
                window,
            ) {
                opened = opened.child(pictures);
            }
            opened
        }
        Opening::FileChangeDiff => {
            let body = diff_sheet::inline_view(window, key, activity, &drawing.workspace, k)?;
            opened.child(body)
        }
        Opening::ApprovalDetail => {
            let Activity::Approval {
                approval,
                tool_activity_id,
                detail_truncated,
                ..
            } = activity
            else {
                return None;
            };
            let mut detail_block = block();
            for line in shaman_client_model::approval::desktop_detail_lines(
                approval,
                *tool_activity_id,
                &drawing.workspace,
            ) {
                detail_block = detail_block.child(
                    text(line)
                        .font(k.ty.mono)
                        .color(c.text_muted)
                        .selectable(true)
                        .wrap()
                        .min_w(0.0),
                );
            }
            if *detail_truncated {
                detail_block = detail_block.child(
                    text(shaman_client_model::approval::APPROVAL_DETAIL_TRUNCATED)
                        .font(k.ty.small)
                        .color(c.text_faint),
                );
            }
            opened.child(detail_block)
        }
        Opening::QuestionnaireDetail => {
            let Activity::Questionnaire {
                questionnaire,
                answer,
                ..
            } = activity
            else {
                return None;
            };
            let mut detail_block = block().gap(6.0);
            let entries =
                shaman_client_model::questionnaire::detail_entries(questionnaire, answer.as_ref());
            let numbered = entries.len() > 1;
            for (index, (asked, answered)) in entries.into_iter().enumerate() {
                let heading = if numbered {
                    format!("{}. {asked}", index + 1)
                } else {
                    asked
                };
                detail_block = detail_block.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(heading)
                                .font(k.ty.small_medium)
                                .color(c.text_base)
                                .selectable(true)
                                .wrap()
                                .min_w(0.0),
                        )
                        .child(
                            text(answered)
                                .font(k.ty.mono)
                                .color(c.text_muted)
                                .selectable(true)
                                .wrap()
                                .min_w(0.0),
                        ),
                );
            }
            opened.child(detail_block)
        }
    })
}

/// What opens a command's Peek the rest of the way, counting the `all` lines it holds: there only at the Peek of one
/// settled, where its last lines hold `hidden` back.
fn show_all(
    key: &str,
    all: usize,
    hidden: usize,
    activity_id: ActivityId,
    fold: FoldDisclosure,
    k: &Kit,
) -> Option<El> {
    if fold != FoldDisclosure::Staged(FoldStep::Peek) || hidden == 0 {
        return None;
    }
    let said = show_all_lines(all);
    Some(
        row().child(
            k.interactive(
                row()
                    .px(6.0)
                    .py(2.0)
                    .radius(k.radius.sm)
                    .child(text(said.clone()).font(k.ty.small).color(k.c.text_muted)),
            )
            .key(show_all_key(key))
            .role("button")
            .label(said)
            .on_press(move |window: &mut Window| {
                window.press_activity(activity_id, fold, fold.marker_press());
            }),
        ),
    )
}

/// One path a File Change touched: the mark of how, in the theme's success for one added and its danger for one
/// deleted, then what the change did to it and the path, in the Transcript's words, which it also says.
pub(crate) fn changed_path(path: &ChangedPath, status: ActivityStatus, k: &Kit) -> El {
    let c = &k.c;
    let (sign, tint) = match path.change {
        PathChange::Add => ("+", theme::role(k, StatusRole::Success)),
        PathChange::Delete => ("−", theme::role(k, StatusRole::Error)),
        PathChange::Rename => ("→", c.icon_muted),
        PathChange::Edit | PathChange::Unknown => ("~", c.icon_muted),
    };
    let said = format!(
        "{} {}",
        path.change.action(status),
        path.path.replace('\n', " ")
    );
    row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .role("group")
        .label(said.clone())
        .child(text(sign).font(k.ty.mono).color(tint))
        .child(
            text(said)
                .font(k.ty.mono)
                .color(c.text_muted)
                .selectable(true)
                .truncate()
                .min_w(0.0),
        )
}

/// A file read's lines as one text, a line to a line, and the spans that colour it as code of the language its
/// name says, from the theme's syntax colours: what the view draws a file read as.
fn highlighted(read: &ShownRead<'_>, drawing: &Drawing) -> (String, Vec<Span>) {
    highlighted_with(read, &drawing.syntax)
}

/// Same as [`highlighted`], reading syntax colours straight from [`Styles`].
pub(crate) fn highlighted_styles(read: &ShownRead<'_>, styles: &Styles) -> (String, Vec<Span>) {
    highlighted_with(read, &styles.syntax)
}

fn highlighted_with(read: &ShownRead<'_>, syntax: &SyntaxTheme) -> (String, Vec<Span>) {
    let content = read.code();
    let lang = rune_kit::syntax::lang_for_path(&read.path.to_string_lossy());
    let spans = syntax.spans(
        &rune_kit::syntax::Highlighter::builtin().highlight(lang, &content),
        0,
    );
    (content, spans)
}

/// The lines of a command's output as one text, a line to a line, and the spans that paint each run of it in the
/// colours and weight it names: an ANSI colour from the theme's 16, any other as given. A run that names nothing is
/// drawn as the text around it is.
fn painted(lines: &[OutputLine], drawing: &Drawing) -> (String, Vec<Span>) {
    painted_with(lines, &drawing.kit, &drawing.ansi)
}

/// Same as [`painted`], reading ANSI colours straight from [`Styles`].
pub(crate) fn painted_styles(lines: &[OutputLine], styles: &Styles) -> (String, Vec<Span>) {
    painted_with(lines, &styles.kit, &styles.ansi)
}

fn painted_with(lines: &[OutputLine], kit: &Kit, ansi: &Ansi) -> (String, Vec<Span>) {
    let mut content = String::new();
    let mut spans = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if at > 0 {
            content.push('\n');
        }
        for run in &line.runs {
            let start = content.len();
            content.push_str(&run.text);
            if let Some(span) = run_span(run.style, start, content.len(), kit, ansi) {
                spans.push(span);
            }
        }
    }
    (content, spans)
}

/// The span a run in `style` is painted with over the bytes `start..end`, or none where it names nothing. Reversed,
/// its colour and its fill trade places, the output's own text colour and the block's fill standing in for whichever
/// it did not name; dim, its colour at half its strength.
fn run_span(style: RunStyle, start: usize, end: usize, kit: &Kit, ansi: &Ansi) -> Option<Span> {
    if style == RunStyle::default() {
        return None;
    }
    let c = &kit.c;
    let mut ink = style.foreground.map(|colour| ansi.painted(colour));
    let mut fill = style.background.map(|colour| ansi.painted(colour));
    if style.reversed == Some(true) {
        (ink, fill) = (
            Some(fill.unwrap_or(c.layer_01)),
            Some(ink.unwrap_or(c.text_muted)),
        );
    }
    if style.dim == Some(true) {
        ink = Some(ink.unwrap_or(c.text_muted).alpha(0.5));
    }
    let mut span = Span::new(start, end);
    span.color = ink;
    if let Some(fill) = fill {
        span = span.bg(fill, 0.0);
    }
    if style.bold == Some(true) {
        span = span.bold();
    }
    if style.italic == Some(true) {
        span = span.italic();
    }
    if style.underline == Some(true) {
        span = span.underline(ink.unwrap_or(c.text_muted));
    }
    Some(span)
}

/// The glyph an Activity's kind is drawn with.
pub(crate) fn kind_glyph(activity: &Activity) -> char {
    use shaman_icons::activity;
    match activity {
        Activity::Command { .. } => activity::COMMAND,
        Activity::ToolCall { .. } => activity::TOOL_CALL,
        Activity::FileChange { .. } => activity::FILE_CHANGE,
        Activity::Reasoning { .. } => activity::REASONING,
        Activity::Approval { .. } => activity::APPROVAL,
        Activity::Questionnaire { .. } => activity::QUESTIONNAIRE,
        Activity::Subagent { .. } => activity::SUBAGENT,
        Activity::Status { .. } => activity::STATUS,
        Activity::Error { .. } => activity::ERROR,
        Activity::Compaction { .. } => activity::COMPACTION,
        Activity::Route { .. } => activity::ROUTE,
        Activity::Reroute { .. } => activity::REROUTE,
        Activity::Move { .. } => activity::MOVE,
        Activity::WatchOutcome { .. } => activity::WATCH_OUTCOME,
        Activity::Unknown { .. } | Activity::ModelCalls { .. } => activity::UNKNOWN,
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
pub(crate) fn activity_line(activity: &Activity, workspace: &std::path::Path) -> String {
    activity_line_named(activity, workspace, None)
}

/// [`activity_line`], naming Providers and Models as `catalog`'s picker holds them for the Origin beside it, the
/// Server the Session lives on.
fn activity_line_named(
    activity: &Activity,
    workspace: &std::path::Path,
    catalog: Option<(&ModelPicker, &Origin)>,
) -> String {
    let provider_name = |provider: &shaman_protocol::ProviderId| {
        catalog
            .map_or_else(
                || shaman_client_model::providers::name_without_catalog(provider),
                |(picker, origin)| picker.display_name_on(origin, provider),
            )
            .to_owned()
    };
    let first = |text: &str| text.lines().next().unwrap_or_default().to_owned();
    let line = match activity {
        Activity::Command { .. } | Activity::ToolCall { .. } | Activity::FileChange { .. } => {
            MemberSummary::of(activity, workspace).line()
        }
        Activity::Reasoning { status, title, .. } => {
            reasoning_header(reasoning_label(*status), title.as_deref())
        }
        Activity::Status { text, .. } | Activity::Error { text, .. } => first(text),
        Activity::Approval { .. } => crate::approval::transcript_row_text(activity, workspace),
        Activity::Questionnaire { .. } => {
            crate::questionnaire::transcript_row_text(activity, workspace)
        }
        Activity::Reroute { reroute, .. } => reroute.sentence(provider_name, |model| {
            catalog
                .map(|(picker, origin)| {
                    picker.actual_model_display_name_on(origin, Some(&reroute.provider), model)
                })
                .unwrap_or_else(|| model_named(model).to_owned())
        }),
        Activity::Route { decision, .. } => {
            let sentence = decision.sentence(provider_name);
            match decision.detail() {
                Some(detail) if !detail.is_empty() => format!("{sentence} · {}", first(detail)),
                _ => sentence,
            }
        }
        Activity::Subagent {
            name,
            description,
            duration_ms,
            ..
        } => {
            let (name, rest) = delegation_words(name, description, *duration_ms);
            format!("{name}{rest}")
        }
        Activity::Move {
            status,
            from,
            to,
            error,
            ..
        } => move_activity_line(*status, from, to, error.as_deref()),
        Activity::Compaction {
            status,
            trigger,
            before_tokens,
            after_tokens,
            error,
            ..
        } => compaction_activity_line(
            *status,
            *trigger,
            *before_tokens,
            *after_tokens,
            error.as_deref(),
        ),
        Activity::WatchOutcome {
            status,
            description,
            summary,
            ..
        } => watch_outcome_line(*status, description, summary.as_deref()),
        Activity::Unknown { kind, .. } => unknown_activity(kind),
        // Never drawn as a row of its own: the Transcript leaves Model Calls out.
        Activity::ModelCalls { .. } => String::new(),
    };
    // Every Activity row is drawn at a fixed single-line height (`MARKER_HEIGHT`), so a hard
    // line break in its label would wrap out of the row and overlap its neighbours.
    if line.contains(['\n', '\r']) {
        line.split_whitespace().collect::<Vec<_>>().join(" ")
    } else {
        line
    }
}

/// What a delegation's line says, in its two parts, between which the place its Subagent was spawned in stands where
/// its row names one: its Subagent's name, then what it was asked, its whitespace one space, and how long it took.
fn delegation_words(name: &str, description: &str, duration_ms: Option<u64>) -> (String, String) {
    let mut rest = String::new();
    let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if !description.is_empty() {
        rest.push_str(": ");
        rest.push_str(&description);
    }
    if let Some(ms) = duration_ms {
        rest.push_str(" · ");
        rest.push_str(&shaman_client_model::transcript::humanized_duration(ms));
    }
    (name.to_owned(), rest)
}

/// Counts the time the open Session's work has been under way, as its Working Indicator says it: wakes the window as
/// the second under way ends, and answers whether what it says has moved since it was last drawn.
pub(crate) fn poll(window: &mut Window, tx: &mut Tx) -> bool {
    let counting = counting(window);
    if let Some((_, wake)) = &counting {
        tx.wake_after(*wake);
    }
    let counted = counting.map(|(said, _)| said);
    if counted == window.counted {
        return false;
    }
    window.counted = counted;
    true
}

/// What the Working Indicator says of how long its work has been under way, now, and how long until that moves: none
/// where it counts no time.
fn counting(window: &Window) -> Option<(String, Duration)> {
    let since = window.model.working_indicator()?.since?;
    let now = window.session_clock.now();
    Some((
        working_elapsed(since, now),
        Duration::from_millis(until_elapsed_moves(since, now)).min(window.timings.live_work_tick),
    ))
}

impl Window {
    /// Flips one Turn between its marker and the work behind it, as pressing its marker does.
    pub(crate) fn toggle_turn(&mut self, turn_id: TurnId) {
        self.act(ReaderAct::Command(SemanticSessionCommand {
            id: SemanticCommandId::TranscriptTurnToggle,
            subject: CommandSubject::Turn(turn_id),
            context: CommandContext::default(),
        }));
    }

    /// Moves an Activity's Fold as a press on what of it was drawn with `fold` asks, at `press`.
    pub(crate) fn press_activity(
        &mut self,
        activity_id: ActivityId,
        fold: FoldDisclosure,
        press: UnitPress,
    ) {
        self.act(ReaderAct::Press(PressedUnit::Activity {
            activity_id,
            fold,
            press,
        }));
    }

    /// Opens the open Session's Activity `activity_id` one step further, as the reader does: a shut one as a press on
    /// its line does, and a Peek the rest of the way as its "Show all" does.
    #[cfg(any(debug_assertions, test))]
    pub(crate) fn open_further(&mut self, activity_id: ActivityId) {
        let Some(fold) = self
            .model
            .open()
            .snapshot()
            .and_then(|snapshot| snapshot.activities.iter().find(|a| a.id() == activity_id))
            .and_then(|found| Opening::disclosure(found, self.model.fold_step(found)))
        else {
            return;
        };
        let press = if fold == FoldDisclosure::Staged(FoldStep::Peek) {
            fold.marker_press()
        } else {
            fold.header_press()
        };
        self.press_activity(activity_id, fold, press);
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
            self.open_tree_entry(route);
        }
    }

    /// Opens the menu a secondary press at `press` offers: "Copy" where there is a selection, and "Copy link" where it
    /// fell on the link to `link`, and nothing else. Where it offers neither, nothing opens.
    pub(crate) fn offer_copy(&mut self, press: PointerPress, link: Option<String>, tx: &mut Tx) {
        let selected = tx
            .text_selection()
            .map(|selection| self.copy_selection_text(selection))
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

#[cfg(test)]
mod tests;
