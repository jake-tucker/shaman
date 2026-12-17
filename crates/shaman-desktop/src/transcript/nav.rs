//! Keyboard navigation and row activation for the open Session's Transcript (spec E10, E16).
//!
//! The Transcript is a single Tab stop immediately before the queued Prompts and the composer:
//! `Shift+Tab` from the draft lands on the queue where there is one and then on the Transcript's
//! latest row; `"Focus transcript"` (`SemanticCommandId::TranscriptFocus`) gets there too.
//!
//! Inside the Transcript:
//! - `↑` and `↓` (and `⌃P` / `⌃N` on macOS alone) walk row to row across the full Transcript,
//!   mounting unmounted virtual rows as they go and stepping into open Turn Folds and FoldRuns.
//! - `Home` and `End` jump to the first and last navigable rows of the Transcript, mounting them.
//! - `PageUp` and `PageDown` page the Transcript viewport.
//! - `Return` or `Space` does what a pointer press on that row does (toggles a Turn Fold, Group,
//!   or Activity; opens a pending Approval or Questionnaire; opens a Subagent;
//!   opens a Message or Prompt picture in the viewer; or opens the Subagent Picker on the Working
//!   Indicator when Subagents are working).
//! - `Esc` returns the keys to the composer (handled in `crate::chords::handle_escape`).

use std::collections::HashSet;

use rune::{Key, KeyEvent, Tx};
use shaman_client_model::chord::{Chord, Key as ModelKey, Modifiers};
use shaman_client_model::keys::{FocusedSurface, KeySurface};
use shaman_client_model::pictures::{PictureSource, message_tiles, readable_dimensions};
use shaman_client_model::transcript::{Opening, RowKey, TranscriptUnit};
use shaman_client_model::view::FoldDisclosure;
use shaman_client_model::visuals::{
    MessageVisualSegmentKind, SessionVisuals, may_mention_visual_uri, segment_agent_message_visuals,
};
use shaman_protocol::{
    Activity, ActivityId, ActivityStatus, ApprovalId, Message, MessageRole, MessageStatus,
    PictureNaming, QuestionnaireId, SessionReference, TurnId,
};

use crate::chords::{ListStep, list_step};
use crate::composer::bare;
use crate::pictures::markdown::drawn_matched_images;
use crate::platform::Platform;
use crate::transcript::{WORKING_INDICATOR, marker_key, message_focus_key, viewport_key};
use crate::window::Window;

/// Desktop-only roving selection memory for the open Session's Transcript.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct TranscriptFocus {
    /// Which Session `selected` belongs to; cleared whenever another Session opens.
    session: Option<SessionReference>,
    /// The focusable element key currently selected in the Transcript, or `None` to default to
    /// the latest row (so `Shift+Tab` from the draft/queue lands on the latest row).
    selected: Option<String>,
    /// Set while a keyboard jump (`↑`/`↓`/`Home`/`End`/`Focus transcript`) is scrolling an
    /// unmounted virtual row into view so a transient unmount blur does not leave `Transcript`.
    navigating_to: Option<String>,
}

impl TranscriptFocus {
    /// Returns the currently selected Transcript stop key for `session`, if any.
    pub(crate) fn active_key(&self, session: &SessionReference) -> Option<&str> {
        (self.session.as_ref() == Some(session))
            .then_some(self.selected.as_deref())
            .flatten()
    }

    /// Whether a virtual-row keyboard jump is currently in flight.
    pub(crate) fn is_navigating(&self) -> bool {
        self.navigating_to.is_some()
    }

    /// Records that Rune focus landed on `key` inside `session`'s Transcript.
    pub(crate) fn note_focused(&mut self, session: SessionReference, key: String) {
        self.session = Some(session);
        self.selected = Some(key);
        self.navigating_to = None;
    }

    /// Records that a keyboard jump is moving focus to `key` inside `session`'s Transcript.
    pub(crate) fn begin_navigation(&mut self, session: SessionReference, key: String) {
        self.session = Some(session);
        self.selected = Some(key.clone());
        self.navigating_to = Some(key);
    }

    /// Clears the saved stop so the next entry defaults to the Transcript's latest row.
    pub(crate) fn clear(&mut self) {
        self.selected = None;
        self.navigating_to = None;
    }
}

/// One keyboard-navigable stop inside the open Session's Transcript.
#[derive(Clone, Debug)]
struct TranscriptStop {
    /// Key of the focusable Rune element for this stop.
    focus_key: String,
    /// Selector passed to `Tx::scroll_into_view_in(viewport, selector)` (`"row"` or `"row/child"`),
    /// which mounts an unmounted virtual row before revealing the target inside it.
    scroll_selector: String,
    /// What `Return` or `Space` does when this stop holds focus.
    action: TranscriptRowAction,
    /// Optional horizontal toolbar buttons (e.g. a Mermaid diagram's actions) navigable with `←`/`→`.
    toolbar: Option<(String, Vec<String>)>,
}

impl TranscriptStop {
    fn contains_key(&self, key: &str) -> bool {
        self.focus_key == key
            || self
                .toolbar
                .as_ref()
                .is_some_and(|(_, keys)| keys.iter().any(|k| k == key))
    }
}

#[derive(Clone, Debug)]
enum TranscriptRowAction {
    None,
    ToggleTurn {
        turn_id: TurnId,
        marker_key: String,
    },
    ToggleGroup {
        group_id: ActivityId,
        collapsed: bool,
        marker_key: String,
    },
    PressActivity {
        activity_id: ActivityId,
        fold: FoldDisclosure,
    },
    OpenApproval(ApprovalId),
    OpenQuestionnaire(QuestionnaireId),
    OpenSession(SessionReference),
    OpenPicture(PictureSource),
    OpenVisual(Box<crate::visuals::VisualActionTarget>),
    ActivateVisual {
        card_key: String,
        session: SessionReference,
        visual_id: shaman_protocol::VisualId,
        focus_after: String,
        focus_after_selector: String,
    },
    OpenSubagentPicker,
    ToggleMermaidSource(crate::mermaid::DiagramId),
    CopyMermaidSource(String),
}

fn unit_focus_key(unit: &TranscriptUnit<'_>, unit_key: &str) -> String {
    match unwrap_turn_member(unit) {
        TranscriptUnit::Message(message, _) if message.role != MessageRole::User => {
            message_focus_key(unit_key)
        }
        TranscriptUnit::Activity(Activity::Reasoning { .. }) => message_focus_key(unit_key),
        TranscriptUnit::TurnFold(_) => marker_key(unit_key),
        _ => unit_key.to_owned(),
    }
}

/// Returns the default focusable stop key for the latest row of the open Session's Transcript
/// (`WORKING_INDICATOR` while the Session works, else the last non-empty row's final stop).
///
/// Runs in O(1) amortized time during view construction so streaming stays fast.
pub(crate) fn latest_stop_key(window: &Window) -> Option<String> {
    if window.model.working_indicator().is_some() {
        return Some(WORKING_INDICATOR.to_owned());
    }
    let rows = window.model.transcript_rows()?;
    for at in (0..rows.len()).rev() {
        let row = *rows.get(at)?;
        let row_key = row.key.to_string();
        let fold_run = matches!(row.key, RowKey::FoldRun(_));
        let found = window.model.read_transcript_row(at, |units| {
            if fold_run {
                units.last().map(|unit| {
                    let inner = unwrap_turn_member(unit);
                    unit_focus_key(inner, &inner.key().to_string())
                })
            } else {
                match units {
                    [TranscriptUnit::TurnFold(_), work @ ..] => match work.last() {
                        Some(unit) => {
                            let inner = unwrap_turn_member(unit);
                            Some(unit_focus_key(inner, &inner.key().to_string()))
                        }
                        None => Some(marker_key(&row_key)),
                    },
                    [unit, ..] => Some(unit_focus_key(unit, &row_key)),
                    [] => None,
                }
            }
        });
        if let Some(Some(key)) = found {
            return Some(key);
        }
    }
    None
}

/// Whether virtual row `at` (keyed `row_key`) contains the focusable stop `target_key`.
pub(crate) fn row_contains_stop(
    window: &Window,
    at: usize,
    row_key: &str,
    fold_run: bool,
    target_key: &str,
) -> bool {
    if !fold_run
        && (target_key == row_key
            || target_key == message_focus_key(row_key)
            || crate::mermaid::is_control_key_for(row_key, target_key)
            || crate::visuals::is_inline_control_key_for(row_key, target_key))
    {
        return true;
    }
    window
        .model
        .read_transcript_row(at, |units| {
            if fold_run {
                units.iter().any(|unit| {
                    let inner = unwrap_turn_member(unit);
                    let ukey = inner.key().to_string();
                    unit_focus_key(inner, &ukey) == target_key
                        || crate::mermaid::is_control_key_for(&ukey, target_key)
                        || crate::visuals::is_inline_control_key_for(&ukey, target_key)
                })
            } else {
                match units {
                    [TranscriptUnit::TurnFold(_), work @ ..] => {
                        target_key == marker_key(row_key)
                            || work.iter().any(|unit| {
                                let inner = unwrap_turn_member(unit);
                                let ukey = inner.key().to_string();
                                unit_focus_key(inner, &ukey) == target_key
                                    || crate::mermaid::is_control_key_for(&ukey, target_key)
                                    || crate::visuals::is_inline_control_key_for(&ukey, target_key)
                            })
                    }
                    _ => false,
                }
            }
        })
        .unwrap_or(false)
}

fn unwrap_turn_member<'a>(unit: &'a TranscriptUnit<'a>) -> &'a TranscriptUnit<'a> {
    match unit {
        TranscriptUnit::TurnMember(inner) => inner.as_ref(),
        other => other,
    }
}

/// Builds the full flat list of keyboard-navigable stops in reading order for the open Session.
/// Invoked only on keyboard input or `"Focus transcript"`, never during view rendering.
fn transcript_stops(window: &Window) -> Vec<TranscriptStop> {
    let mut stops = Vec::new();
    let Some(session) = window.model.open().reference().cloned() else {
        return stops;
    };
    let count = window.model.transcript_rows().map_or(0, |rows| rows.len());
    for at in 0..count {
        let Some(row) = window
            .model
            .transcript_rows()
            .and_then(|rows| rows.get(at).copied())
        else {
            continue;
        };
        let row_key = row.key.to_string();
        let fold_run = matches!(row.key, RowKey::FoldRun(_));
        window.model.read_transcript_row(at, |units| {
            if fold_run {
                for unit in units {
                    let inner = unwrap_turn_member(unit);
                    let unit_key = inner.key().to_string();
                    stops.push(TranscriptStop {
                        focus_key: unit_focus_key(inner, &unit_key),
                        scroll_selector: format!("{row_key}/{unit_key}"),
                        action: action_for_unit(window, inner, &unit_key),
                        toolbar: None,
                    });
                    push_mermaid_stops(window, &session, &row_key, inner, &unit_key, &mut stops);
                    push_visual_stops(window, &session, &row_key, inner, &unit_key, &mut stops);
                }
            } else {
                match units {
                    [TranscriptUnit::TurnFold(marker), work @ ..] => {
                        let mkey = marker_key(&row_key);
                        stops.push(TranscriptStop {
                            focus_key: mkey.clone(),
                            scroll_selector: format!("{row_key}/{mkey}"),
                            action: TranscriptRowAction::ToggleTurn {
                                turn_id: marker.turn_id,
                                marker_key: mkey,
                            },
                            toolbar: None,
                        });
                        for unit in work {
                            let inner = unwrap_turn_member(unit);
                            let unit_key = inner.key().to_string();
                            stops.push(TranscriptStop {
                                focus_key: unit_focus_key(inner, &unit_key),
                                scroll_selector: format!("{row_key}/{unit_key}"),
                                action: action_for_unit(window, inner, &unit_key),
                                toolbar: None,
                            });
                            push_mermaid_stops(
                                window, &session, &row_key, inner, &unit_key, &mut stops,
                            );
                            push_visual_stops(
                                window, &session, &row_key, inner, &unit_key, &mut stops,
                            );
                        }
                    }
                    [unit, ..] => {
                        stops.push(TranscriptStop {
                            focus_key: unit_focus_key(unit, &row_key),
                            scroll_selector: row_key.clone(),
                            action: action_for_unit(window, unit, &row_key),
                            toolbar: None,
                        });
                        push_mermaid_stops(window, &session, &row_key, unit, &row_key, &mut stops);
                        push_visual_stops(window, &session, &row_key, unit, &row_key, &mut stops);
                    }
                    [] => {}
                }
            }
        });
    }
    if window.model.working_indicator().is_some() {
        let action = if window.model.has_subagents_to_browse() {
            TranscriptRowAction::OpenSubagentPicker
        } else {
            TranscriptRowAction::None
        };
        stops.push(TranscriptStop {
            focus_key: WORKING_INDICATOR.to_owned(),
            scroll_selector: WORKING_INDICATOR.to_owned(),
            action,
            toolbar: None,
        });
    }
    stops
}

fn push_mermaid_stops(
    window: &Window,
    session: &SessionReference,
    row_key: &str,
    unit: &TranscriptUnit<'_>,
    unit_key: &str,
    stops: &mut Vec<TranscriptStop>,
) {
    let (content, streaming) = match unwrap_turn_member(unit) {
        TranscriptUnit::Message(message, _) if message.role != MessageRole::User => (
            message.content.as_str(),
            message.status == MessageStatus::Streaming,
        ),
        TranscriptUnit::Activity(Activity::Reasoning {
            content, status, ..
        }) => (content.as_str(), *status == ActivityStatus::Active),
        _ => return,
    };
    if !crate::mermaid::may_contain_mermaid(content) {
        return;
    }
    let styles = crate::theme::styles(window.theme, crate::theme::Form::Dark);
    let scope = crate::mermaid::transcript_scope(session, unit_key);
    for stop in crate::mermaid::diagram_keyboard_stops(content, streaming, &styles.markdown) {
        match stop {
            crate::mermaid::DiagramKeyboardStop::Rendered { index } => {
                let keys = crate::mermaid::toolbar_keys(unit_key, index).to_vec();
                let toggle = keys[0].clone();
                stops.push(TranscriptStop {
                    scroll_selector: format!("{row_key}/{toggle}"),
                    focus_key: toggle,
                    action: TranscriptRowAction::ToggleMermaidSource(
                        crate::mermaid::DiagramId::new(scope.clone(), index),
                    ),
                    toolbar: Some((row_key.to_owned(), keys)),
                });
            }
            crate::mermaid::DiagramKeyboardStop::Fallback { index, source } => {
                let copy = crate::mermaid::copy_source_key(unit_key, index);
                stops.push(TranscriptStop {
                    scroll_selector: format!("{row_key}/{copy}"),
                    focus_key: copy,
                    action: TranscriptRowAction::CopyMermaidSource(source),
                    toolbar: None,
                });
            }
        }
    }
}

fn push_visual_stops(
    window: &Window,
    session: &SessionReference,
    row_key: &str,
    unit: &TranscriptUnit<'_>,
    unit_key: &str,
    stops: &mut Vec<TranscriptStop>,
) {
    match unwrap_turn_member(unit) {
        TranscriptUnit::UnplacedVisual { visual, .. } => {
            let card_key = crate::visuals::inline_card_key(unit_key, 0);
            if window.can_activate_visual_card(&card_key) {
                let activate = crate::visuals::inline_activate_key(&card_key);
                let focus_after_selector = if row_key == unit_key {
                    row_key.to_owned()
                } else {
                    format!("{row_key}/{unit_key}")
                };
                stops.push(TranscriptStop {
                    scroll_selector: format!("{row_key}/{activate}"),
                    focus_key: activate,
                    action: TranscriptRowAction::ActivateVisual {
                        card_key,
                        session: session.clone(),
                        visual_id: visual.visual_id.clone(),
                        focus_after: unit_key.to_owned(),
                        focus_after_selector,
                    },
                    toolbar: None,
                });
            }
        }
        TranscriptUnit::Message(message, _)
            if message.role == MessageRole::Agent && may_mention_visual_uri(&message.content) =>
        {
            let Some(snapshot) = window.model.open().snapshot() else {
                return;
            };
            let visuals = SessionVisuals::of(snapshot);
            if visuals.is_empty() {
                return;
            }
            let mut index = 0usize;
            for segment in segment_agent_message_visuals(&message.content, &visuals) {
                if let MessageVisualSegmentKind::Visual(placed) = segment.kind {
                    let card_key = crate::visuals::inline_card_key(unit_key, index);
                    let expand = crate::visuals::inline_expand_key(unit_key, index);
                    let expand_selector = format!("{row_key}/{expand}");
                    let mut toolbar_keys = Vec::new();
                    if window.visuals.has_live_instance(&card_key) {
                        toolbar_keys.push(crate::visuals::inline_restart_key(&card_key));
                    }
                    toolbar_keys.push(expand.clone());
                    toolbar_keys.push(crate::visuals::inline_more_key(&card_key));
                    index += 1;
                    if window.can_activate_visual_card(&card_key) {
                        let activate = crate::visuals::inline_activate_key(&card_key);
                        stops.push(TranscriptStop {
                            scroll_selector: format!("{row_key}/{activate}"),
                            focus_key: activate,
                            action: TranscriptRowAction::ActivateVisual {
                                card_key: card_key.clone(),
                                session: session.clone(),
                                visual_id: placed.visual.visual_id.clone(),
                                focus_after: expand.clone(),
                                focus_after_selector: expand_selector.clone(),
                            },
                            toolbar: None,
                        });
                    }
                    stops.push(TranscriptStop {
                        scroll_selector: expand_selector,
                        focus_key: expand.clone(),
                        action: TranscriptRowAction::OpenVisual(Box::new(
                            crate::visuals::VisualActionTarget {
                                session: session.clone(),
                                display_title: placed.label,
                                visual: placed.visual,
                                instance_key: card_key,
                                returns_to: Some(expand),
                                in_viewer: false,
                            },
                        )),
                        toolbar: Some((row_key.to_owned(), toolbar_keys)),
                    });
                }
            }
        }
        _ => {}
    }
}

fn action_for_unit(window: &Window, unit: &TranscriptUnit<'_>, key: &str) -> TranscriptRowAction {
    match unit {
        TranscriptUnit::Message(message, _) if message.role == MessageRole::User => {
            first_prompt_picture(window, message)
                .map_or(TranscriptRowAction::None, TranscriptRowAction::OpenPicture)
        }
        TranscriptUnit::Message(message, _) => first_agent_message_picture(message)
            .map_or(TranscriptRowAction::None, TranscriptRowAction::OpenPicture),
        TranscriptUnit::Provisional(_) => TranscriptRowAction::None,
        TranscriptUnit::Group {
            members, expanded, ..
        } => {
            let Some(first) = members.first() else {
                return TranscriptRowAction::None;
            };
            TranscriptRowAction::ToggleGroup {
                group_id: first.id(),
                collapsed: !expanded,
                marker_key: marker_key(key),
            }
        }
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            action_for_activity(window, activity)
        }
        TranscriptUnit::TurnMember(inner) => action_for_unit(window, inner, key),
        TranscriptUnit::TurnFold(marker) => TranscriptRowAction::ToggleTurn {
            turn_id: marker.turn_id,
            marker_key: marker_key(key),
        },
        TranscriptUnit::UnplacedVisual { visual, .. } => window
            .model
            .open()
            .reference()
            .cloned()
            .map_or(TranscriptRowAction::None, |session| {
                TranscriptRowAction::OpenVisual(Box::new(crate::visuals::VisualActionTarget {
                    session,
                    display_title: visual.title.clone(),
                    visual: visual.clone(),
                    instance_key: crate::visuals::inline_card_key(key, 0),
                    returns_to: Some(key.to_owned()),
                    in_viewer: false,
                }))
            }),
    }
}

fn action_for_activity(window: &Window, activity: &Activity) -> TranscriptRowAction {
    let model = &window.model;
    if let Activity::Subagent { session_id, .. } = activity {
        return model
            .open()
            .reference()
            .map(|open| SessionReference::new(open.origin.clone(), *session_id))
            .map_or(TranscriptRowAction::None, TranscriptRowAction::OpenSession);
    }
    if let Activity::Approval { approval, .. } = activity
        && model
            .open()
            .snapshot()
            .is_some_and(|s| s.pending_approvals.contains(&approval.id))
    {
        return TranscriptRowAction::OpenApproval(approval.id);
    }
    if let Activity::Questionnaire { questionnaire, .. } = activity
        && model.open().snapshot().is_some_and(|s| {
            shaman_client_model::questionnaire::is_answerable_in(s, questionnaire.id)
        })
    {
        return TranscriptRowAction::OpenQuestionnaire(questionnaire.id);
    }
    let step = model.fold_step(activity);
    let can_open = match activity {
        Activity::FileChange { .. } => model.file_change_can_open(activity),
        _ => true,
    };
    let Some(fold) = can_open
        .then(|| Opening::disclosure(activity, step))
        .flatten()
    else {
        return TranscriptRowAction::None;
    };
    TranscriptRowAction::PressActivity {
        activity_id: activity.id(),
        fold,
    }
}

fn first_prompt_picture(window: &Window, message: &Message) -> Option<PictureSource> {
    let snapshot = window.model.open().snapshot()?;
    message
        .attachments
        .iter()
        .enumerate()
        .find_map(|(index, binding)| {
            let descriptor = snapshot.attachment(&binding.attachment_id)?;
            readable_dimensions(descriptor)?;
            Some(PictureSource::PromptAttachment {
                message_id: message.id,
                index,
            })
        })
}

fn first_agent_message_picture(message: &Message) -> Option<PictureSource> {
    if message.pictures.is_empty() {
        return None;
    }
    let matched = drawn_matched_images(message);
    for (occurrence, (src, _)) in matched.iter().enumerate() {
        let entry = message
            .pictures
            .iter()
            .find(|entry| entry.named_as() == PictureNaming::Image && entry.name() == src.as_str());
        if entry
            .and_then(|entry| entry.kept())
            .and_then(readable_dimensions)
            .is_some()
        {
            return Some(PictureSource::MessageImage {
                message_id: message.id,
                occurrence,
            });
        }
    }
    let drawn_names: HashSet<&str> = matched.iter().map(|(src, _)| src.as_str()).collect();
    for tile in message_tiles(&message.pictures, &drawn_names) {
        if readable_dimensions(tile.descriptor).is_some() {
            return Some(PictureSource::MessageTile {
                message_id: message.id,
                attachment_id: tile.descriptor.id.clone(),
            });
        }
    }
    None
}

/// Like paging, following the Transcript is local to the surface holding the keys.
pub(super) fn follow_chord(platform: Platform) -> Chord {
    match platform {
        Platform::Mac => Chord::new(ModelKey::Down, Modifiers::PRIMARY),
        Platform::Windows | Platform::Linux => Chord::new(ModelKey::End, Modifiers::CONTROL),
    }
}

/// Paging and following share one handler across the Transcript and the controls below it.
/// A draft takes the follow chord for its own caret until the caret reaches the end.
pub(crate) fn scroll_key(
    window: &mut Window,
    ev: &KeyEvent,
    tx: &mut Tx,
    can_follow: bool,
) -> bool {
    if bare(ev.mods) && matches!(ev.key, Key::PageUp | Key::PageDown) {
        if let Some(session) = window.model.open().reference() {
            let pages = if ev.key == Key::PageUp { -1 } else { 1 };
            tx.scroll_page(viewport_key(session), pages);
        }
        return true;
    }
    if can_follow && crate::chords::matches(window.platform, ev, follow_chord(window.platform)) {
        window.follow_latest(tx);
        return true;
    }
    false
}

/// Key handler for the Transcript, including the pinned Working Indicator.
pub(crate) fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open()
        || window.visuals.has_interactive_focus()
        || window.model.key_surface() != KeySurface::Transcript
    {
        return false;
    }
    let Some(session) = window.model.open().reference().cloned() else {
        return false;
    };

    if scroll_key(window, ev, tx, true) {
        return true;
    }
    if bare(ev.mods) && matches!(ev.key, Key::Left | Key::Right) {
        let delta: isize = if ev.key == Key::Left { -1 } else { 1 };
        if let Some(active) = window
            .transcript_focus
            .active_key(&session)
            .map(str::to_owned)
        {
            let stops = transcript_stops(window);
            if let Some((row_key, keys)) = stops.iter().find_map(|stop| {
                let (row_key, keys) = stop.toolbar.as_ref()?;
                keys.iter().any(|k| k == &active).then_some((row_key, keys))
            }) && let Some(pos) = keys.iter().position(|k| k == &active)
            {
                let next_pos = pos.saturating_add_signed(delta).min(keys.len() - 1);
                let next_key = &keys[next_pos];
                scroll_and_focus_key(
                    window,
                    &session,
                    &format!("{row_key}/{next_key}"),
                    next_key,
                    tx,
                );
                return true;
            }
        }
    }
    let step = list_step(window.platform, ev);
    let jump = if bare(ev.mods) {
        match ev.key {
            Key::Home => Some(true),
            Key::End => Some(false),
            _ => None,
        }
    } else {
        None
    };

    if step.is_some() || jump.is_some() {
        let stops = transcript_stops(window);
        if stops.is_empty() {
            return false;
        }
        let cur = window
            .transcript_focus
            .active_key(&session)
            .and_then(|key| stops.iter().position(|stop| stop.contains_key(key)))
            .unwrap_or(stops.len() - 1);
        let next = match (step, jump) {
            (_, Some(true)) => 0,
            (_, Some(false)) => stops.len() - 1,
            (Some(ListStep::Previous), _) => cur.saturating_sub(1),
            (Some(ListStep::Next), _) => (cur + 1).min(stops.len() - 1),
            (None, None) => cur,
        };
        let target = &stops[next];
        if target.focus_key == WORKING_INDICATOR {
            // Walking to the last item or pressing End deliberately returns to the latest output.
            tx.scroll_to_bottom(viewport_key(&session));
        }
        scroll_and_focus_stop(window, &session, target, tx);
        return true;
    }

    let activate =
        bare(ev.mods) && (ev.key == Key::Enter || matches!(&ev.key, Key::Text(s) if s == " "));
    if activate {
        if tx.key_repeat() {
            return true;
        }
        let stops = transcript_stops(window);
        let active = window.transcript_focus.active_key(&session);
        let Some(stop) = active
            .and_then(|key| stops.iter().find(|stop| stop.focus_key == key))
            .or_else(|| active.is_none().then(|| stops.last()).flatten())
            .cloned()
        else {
            return false;
        };
        activate_stop(window, stop, tx);
        return true;
    }

    false
}

fn activate_stop(window: &mut Window, stop: TranscriptStop, tx: &mut Tx) {
    match stop.action {
        TranscriptRowAction::None => {}
        TranscriptRowAction::ToggleTurn {
            turn_id,
            marker_key,
        } => {
            tx.keep_on_screen(marker_key);
            window.toggle_turn(turn_id);
        }
        TranscriptRowAction::ToggleGroup {
            group_id,
            collapsed,
            marker_key,
        } => {
            tx.keep_on_screen(marker_key);
            window.press_group(group_id, collapsed);
        }
        TranscriptRowAction::PressActivity { activity_id, fold } => {
            window.press_activity(activity_id, fold, fold.header_press());
        }
        TranscriptRowAction::OpenApproval(id) => {
            window.open_specific_approval(id);
        }
        TranscriptRowAction::OpenQuestionnaire(id) => {
            window.open_specific_questionnaire(id);
        }
        TranscriptRowAction::OpenSession(target) => {
            window.open_tree_entry(target);
            window.focus_main_foot(tx);
        }
        TranscriptRowAction::OpenPicture(source) => {
            window.open_viewer(source, tx);
        }
        TranscriptRowAction::OpenVisual(target) => {
            window.dispatch_visual_open_instance(
                target.session,
                target.visual,
                target.display_title,
                target.instance_key,
                target.returns_to,
                tx,
            );
        }
        TranscriptRowAction::ActivateVisual {
            card_key,
            session,
            visual_id,
            focus_after,
            focus_after_selector,
        } => {
            if window.dispatch_visual_activate(card_key, session.clone(), visual_id, tx) {
                scroll_and_focus_key(window, &session, &focus_after_selector, &focus_after, tx);
            }
        }
        TranscriptRowAction::OpenSubagentPicker => {
            if window.open_subagent_picker() {
                tx.focus_when_shown(crate::subagent::SUBAGENT_PICKER_KEY, false);
            }
        }
        TranscriptRowAction::ToggleMermaidSource(id) => {
            window.toggle_mermaid_source(id);
        }
        TranscriptRowAction::CopyMermaidSource(source) => {
            window.copy_mermaid_source(&source, false, tx);
        }
    }
}

fn scroll_and_focus_stop(
    window: &mut Window,
    session: &SessionReference,
    target: &TranscriptStop,
    tx: &mut Tx,
) {
    // The indicator is already visible. Restoring focus to it must leave the reader in place.
    if target.focus_key != WORKING_INDICATOR {
        tx.scroll_into_view_in(viewport_key(session), target.scroll_selector.clone());
    }
    focus_stop(window, session, target.focus_key.clone(), tx);
}

fn scroll_and_focus_key(
    window: &mut Window,
    session: &SessionReference,
    scroll_selector: &str,
    focus_key: &str,
    tx: &mut Tx,
) {
    tx.scroll_into_view_in(viewport_key(session), scroll_selector.to_owned());
    focus_stop(window, session, focus_key.to_owned(), tx);
}

fn focus_stop(window: &mut Window, session: &SessionReference, key: String, tx: &mut Tx) {
    if tx.focused() == Some(key.as_str()) {
        window.transcript_focus.note_focused(session.clone(), key);
    } else {
        window
            .transcript_focus
            .begin_navigation(session.clone(), key.clone());
        tx.focus_when_shown(key, true);
    }
}

impl Window {
    /// Follow output without moving a draft's caret. Only a reader walking the Transcript
    /// needs a new keyboard stop when their row leaves the viewport.
    pub(crate) fn follow_latest(&mut self, tx: &mut Tx) {
        if let Some(session) = self.model.open().reference().cloned() {
            tx.scroll_to_bottom(viewport_key(&session));
            if self.model.key_surface() == KeySurface::Transcript
                && let Some(key) = latest_stop_key(self)
            {
                focus_stop(self, &session, key, tx);
            }
        } else if self.model.provisional().is_some() {
            tx.scroll_to_bottom(super::foot::PROVISIONAL);
        }
    }

    /// Carries out `"Focus transcript"` (`SemanticCommandId::TranscriptFocus`) and restores focus
    /// to the Transcript when the Command Palette closes over it (spec E16).
    pub(crate) fn focus_transcript(&mut self, tx: &mut Tx) -> bool {
        let Some(session) = self.model.open().reference().cloned() else {
            return false;
        };
        let stops = transcript_stops(self);
        let active = self
            .transcript_focus
            .active_key(&session)
            .map(str::to_owned);
        let Some(target) = active
            .as_deref()
            .and_then(|key| stops.iter().find(|stop| stop.contains_key(key)))
            .or_else(|| stops.last())
            .cloned()
        else {
            return false;
        };
        let (selector, focus_key) = match active.as_deref() {
            Some(key) if key != target.focus_key => {
                if let Some((row_key, _)) = &target.toolbar {
                    (format!("{row_key}/{key}"), key.to_owned())
                } else {
                    (target.scroll_selector.clone(), target.focus_key.clone())
                }
            }
            _ => (target.scroll_selector.clone(), target.focus_key.clone()),
        };
        self.leave_aside();
        self.queue.focused = false;
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.model.close_subagent_picker();
        self.set_model_focus(FocusedSurface::Transcript);
        self.synced_surface = Some(self.model.key_surface());
        scroll_and_focus_key(self, &session, &selector, &focus_key, tx);
        true
    }
}
