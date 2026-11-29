//! The Session the main view has open: its Title, its Transcript and the composer beneath.
//!
//! The Transcript is `virtual_rows` on a growth stack inside a `stick_bottom` scroll, one row a unit, keyed and
//! revised as the rows the model keeps say ([`shaman_client_model::transcript::TranscriptRows`]): only the rows in view
//! are built, a `memo` around each keeps the ones whose revision has not moved, and the list rereads its keys only as
//! their version moves. Following the foot while the reader is there, and holding their place while they have
//! scrolled back, is the scroll's. The rows are plain: how each unit is drawn, Markdown and colours and the rest, is
//! the Transcript's own issue's, which takes these rows as they stand.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{El, GrowthSpec, ScrollSpec, col, el, memo, text, text_input};
use rune_kit::Kit;
use shaman_client_model::transcript::{
    GroupableKind, KeysVersion, TranscriptUnit, humanized_duration, reasoning_header,
    reasoning_label, work_counts,
};
use shaman_protocol::{Activity, MessageRole, MessageStatus, SessionReference};

use crate::window::Window;

/// A row's height before it is measured, in points.
const ROW_ESTIMATE: f32 = 64.0;

/// How far the Transcript's rows and the composer stand from the pane's sides, in points.
const INSET: f32 = 20.0;

/// What the pane says while no Session is open.
pub(crate) const CHOOSE: &str = "Choose a session to read it here";

/// What the composer says while it is empty.
pub(crate) const PLACEHOLDER: &str = "Write a prompt";

/// The key of the text a Transcript's row keyed `row` says, its row's key being its unit's
/// ([`shaman_client_model::transcript::UnitKey`]'s spelling).
pub(crate) fn text_key(row: &str) -> String {
    format!("{row}-text")
}

/// The key of the scroll viewport a Session's Transcript is read in: one for each Session, so each opens at its foot.
pub(crate) fn viewport_key(session: &SessionReference) -> String {
    format!("transcript-{}", session.session_id)
}

/// The pane: the open Session, or what to do while none is.
pub(crate) fn view(window: &Window, kit: &Kit, version: u64) -> El {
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
        return pane.center().child(
            text(error.to_owned())
                .key("opening-error")
                .font(kit.ty.body)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    let (Some(reference), Some(snapshot)) = (open.reference(), open.snapshot()) else {
        // Still on its way: the pane stands empty until it lands.
        return pane;
    };
    pane.child(
        text(snapshot.title.clone())
            .key("session-title")
            .font(kit.ty.ui_medium)
            .color(kit.c.text_base)
            .truncate()
            .px(INSET)
            .py(10.0),
    )
    .child(transcript(window, reference, kit, version))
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
                .color(kit.c.text_faint),
        );
    }
    none.child(
        text(CHOOSE)
            .key("choose-session")
            .font(kit.ty.small)
            .color(kit.c.text_muted),
    )
}

/// The Transcript: the rows the model keeps, each built only in view and kept while its revision stands. `version`
/// names the styles the rows are drawn in, so a row drawn in other colours is drawn again.
fn transcript(window: &Window, session: &SessionReference, kit: &Kit, version: u64) -> El {
    let (count, keys_version) = window
        .model
        .transcript_rows()
        .map_or((0, KeysVersion::default()), |rows| {
            (rows.len(), rows.keys_version())
        });
    let kit = Rc::new(kit.clone());
    let rows = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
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
                    window
                        .model
                        .read_transcript_unit(at, |unit| unit_row(&key, unit, &kit))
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
        .scroll(ScrollSpec::stick_bottom())
        .child(rows)
}

/// One unit as a row, keyed `key`: a Message as its text, the reader's own on a card; anything else as one line
/// saying what it is. What a row says is its text, keyed as [`text_key`] says.
fn unit_row(key: &str, unit: &TranscriptUnit<'_>, kit: &Kit) -> El {
    let row = col()
        .key(key.to_owned())
        .w_full()
        .min_w(0.0)
        .px(INSET)
        .py(6.0);
    let body = |said: String, color| {
        text(said)
            .key(text_key(key))
            .font(kit.ty.body)
            .color(color)
            .selectable(true)
            .wrap()
            .w_full()
            .min_w(0.0)
    };
    match unit {
        TranscriptUnit::Message(message, _) => {
            let said = body(message.content.clone(), kit.c.text_base);
            if message.role == MessageRole::User {
                row.child(
                    col()
                        .w_full()
                        .min_w(0.0)
                        .padding(10.0)
                        .radius(8.0)
                        .fill(kit.c.layer_01)
                        .child(said),
                )
            } else {
                let streaming = message.status == MessageStatus::Streaming;
                row.child(said.color(if streaming {
                    kit.c.text_muted
                } else {
                    kit.c.text_base
                }))
            }
        }
        TranscriptUnit::Provisional(pending) => row.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(10.0)
                .radius(8.0)
                .fill(kit.c.layer_01)
                .child(body(pending.prompt.text.clone(), kit.c.text_muted)),
        ),
        TranscriptUnit::TurnMember(inner) => unit_row(key, inner, kit).pl(INSET * 2.0),
        other => row.child(
            body(line(other), kit.c.text_muted)
                .font(kit.ty.small)
                .truncate(),
        ),
    }
}

/// The one line a unit that is not a Message says of itself, in the words the model gives for it where it gives any.
fn line(unit: &TranscriptUnit<'_>) -> String {
    match unit {
        TranscriptUnit::Activity(activity) | TranscriptUnit::GroupMember(activity) => {
            activity_line(activity)
        }
        TranscriptUnit::Group {
            kind: GroupableKind::Work,
            members,
            ..
        } => work_counts(members).join(" · "),
        // A run of Reasoning reads as where it arrived: its latest block.
        TranscriptUnit::Group {
            kind: GroupableKind::Reasoning,
            members,
            ..
        } => members
            .last()
            .map(|latest| activity_line(latest))
            .unwrap_or_default(),
        TranscriptUnit::TurnFold(marker) => marker.label(),
        TranscriptUnit::Message(message, _) => message.content.clone(),
        TranscriptUnit::Provisional(pending) => pending.prompt.text.clone(),
        TranscriptUnit::TurnMember(inner) => line(inner),
    }
}

/// What an Activity was, in a line.
fn activity_line(activity: &Activity) -> String {
    let first = |text: &str| text.lines().next().unwrap_or_default().to_owned();
    match activity {
        Activity::Command { command, .. } => first(command),
        Activity::ToolCall { name, .. } => name.clone(),
        Activity::Reasoning {
            status,
            title,
            duration_ms,
            ..
        } => {
            let mut said = reasoning_header(reasoning_label(*status), title.as_deref());
            if let Some(duration_ms) = duration_ms {
                said.push_str(" · ");
                said.push_str(&humanized_duration(*duration_ms));
            }
            said
        }
        Activity::FileChange { .. } => work_counts(&[activity]).join(""),
        Activity::Status { text, .. } | Activity::Error { text, .. } => first(text),
        Activity::Subagent { name, .. } => format!("Subagent: {name}"),
        Activity::Approval { .. } => "Approval".to_owned(),
        Activity::Questionnaire { .. } => "Question".to_owned(),
        Activity::Compaction { .. } => "Compaction".to_owned(),
        Activity::Move { .. } => "Move".to_owned(),
        Activity::Subsession { .. } => "Subsession".to_owned(),
        _ => "Activity".to_owned(),
    }
}

/// The composer: Return sends what it holds to the open Session, and the line beneath it says what became of that
/// where the model has something to say.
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
    let mut foot = col()
        .key("composer-foot")
        .w_full()
        .px(INSET)
        .pb(INSET)
        .gap(6.0)
        .child(field);
    if let Some(said) = window.model.composer_line() {
        foot = foot.child(
            text(said.to_owned())
                .key("composer-line")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    foot
}

#[cfg(test)]
mod tests;
