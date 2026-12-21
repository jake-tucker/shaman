//! What `/serve`'s overlay draws of the Peers paired with this machine: the
//! view it opens on, and the editor of what one of them, or whoever redeems an
//! Invite being begun, may do here.
//!
//! Both share out the Rows a small terminal gives them: what asks for a second
//! press, and the keys, are never what is left out, and neither is the row the
//! keys are on.

use ratatui::{
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};
use shaman_client_model::{
    connectivity::ServingDiscoveryState,
    paired_peers::{ALLOWED, PeerReading},
};

use crate::{
    protocol::{ListenerState, Peer, RelayState, SessionTimestamp},
    theme::Theme,
};

use super::super::{
    grant_editor::GrantRow, list_window::WindowEntry, serve_overlay::GrantEditorView,
    slots::truncate_to_width, state::TuiState,
};
use super::{key_lines, serve_identity_lines, wrapped_lines};

/// A part of the view, with how readily it gives way to a box too short for all
/// of them: the highest first.
struct Part {
    gives_way: u8,
    lines: Vec<Line<'static>>,
}

/// Leaves out of `parts`, whole, as many as it takes for the rest to fit in
/// `room` Rows, or for nothing but what never gives way to be left.
fn fit(parts: &mut [Part], room: usize) {
    while parts.iter().map(|part| part.lines.len()).sum::<usize>() > room {
        let Some(first) = parts
            .iter_mut()
            .filter(|part| part.gives_way > 0 && !part.lines.is_empty())
            .max_by_key(|part| part.gives_way)
        else {
            return;
        };
        first.lines.clear();
    }
}

/// The view `/serve` opens on: how Serving stands, the Invite this Client
/// issued while it stands, the Peers, and what their removal asks for.
pub(super) fn peers_lines(state: &TuiState, area: Rect, theme: &Theme) -> Vec<Line<'static>> {
    let overlay = &state.serve_overlay;
    if let Some(interactive) = overlay.interactive() {
        let width = area.width.saturating_sub(2);
        use crate::tui::interactive_pairing::RenderExchange;
        return interactive.render_lines(state.interactive_now(), width, theme);
    }
    let peers = state.model.peers();
    let width = area.width.saturating_sub(2);
    let height = usize::from(area.height.saturating_sub(2));
    let selected = overlay.selected(peers);
    let now = state.session_now();

    overlay.secret_scroll.set(0);
    if state.model.issuance().revealed
        && overlay.invite_ended(state.invite_now()).is_none()
        && let Some(invite) = state.model.private_invite(state.invite_now())
    {
        let mut lines = wrapped_lines(&invite.invite.0, width, theme.text.primary);
        let mut hints = wrapped_lines(
            "↑↓ scroll · t hide invite · Ctrl+C copy invite",
            width,
            theme.text.subdued,
        );
        if let Some(message) = &state.model.issuance().message {
            let note = wrapped_lines(message, width, theme.text.subdued);
            if note.len() + hints.len() < height {
                hints.extend(note);
            }
        }
        let room = height.saturating_sub(hints.len()).max(1);
        if lines.len() + 6 > height {
            overlay.secret_scroll.set(lines.len().saturating_sub(room));
            let offset = overlay.secret_row.min(overlay.secret_scroll.get());
            return lines.drain(offset..).take(room).chain(hints).collect();
        }
    }
    let groups = peers
        .iter()
        .enumerate()
        .map(|(index, peer)| peer_lines(peer, now, Some(index) == selected, width, theme))
        .collect::<Vec<_>>();
    let heading = match peers.len() {
        0 => "No peers paired yet".to_owned(),
        count => format!("Paired peers ({count})"),
    };
    let asked = overlay.removal_asked(peers);
    let mut said = Vec::new();
    if state.serve_peer_details_open
        && let Some(peer) = selected.and_then(|idx| peers.get(idx))
    {
        let reading = PeerReading::of(peer, now);
        said.push(Line::styled(
            format!("Peer details · {}", peer.name),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        said.extend(wrapped_lines(
            &format!("Fingerprint: {}", peer.fingerprint),
            width,
            theme.text.primary,
        ));
        if let Some(machine) = state
            .model
            .machines()
            .into_iter()
            .find(|m| m.fingerprint == peer.fingerprint)
        {
            said.extend(wrapped_lines(
                &format!("Outbound · {}: {}", machine.name(), machine.outbound()),
                width,
                theme.text.primary,
            ));
            said.extend(wrapped_lines(
                &format!("Inbound · {}: {}", peer.name, machine.inbound()),
                width,
                theme.text.primary,
            ));
        }
        if let Some(identity) = reading.identity {
            if let Some(failed) = identity.failed_attempt {
                if let Some(saved_label) = failed.saved_pairing_label {
                    said.extend(wrapped_lines(&saved_label, width, theme.text.subdued));
                }
                said.extend(wrapped_lines(
                    failed.failed_attempt_message,
                    width,
                    theme.text.subdued,
                ));
            } else {
                if let Some(alg) = identity.algorithm
                    && !identity.unknown
                {
                    said.extend(wrapped_lines(
                        &format!("Algorithm: {alg}"),
                        width,
                        theme.text.subdued,
                    ));
                }
                said.extend(wrapped_lines(
                    identity.storage_claim,
                    width,
                    theme.text.subdued,
                ));
            }
        }
        let (live, history) = state.model.access_reading().incoming(&peer.id);
        // Leave room for the controls. Copy includes every retained event.
        let history = &history[history.len().saturating_sub(4)..];
        for line in
            shaman_client_model::connectivity::incoming_details(&peer.id, live, history).lines()
        {
            said.extend(wrapped_lines(line, width, theme.text.subdued));
        }
        said.extend(wrapped_lines(
            "y copy fingerprint · c copy redacted history · v hide details",
            width,
            theme.text.subdued,
        ));
    }
    if let Some((target, words)) = &asked {
        said.extend(wrapped_lines(
            &words.question,
            width,
            theme.feedback.warning.add_modifier(Modifier::BOLD),
        ));
        let effects = state.model.removal_effects(target, "this machine", words);
        said.extend(wrapped_lines(&effects, width, theme.feedback.warning));
    } else if overlay.is_removing() {
        said.push(Line::styled("Removing…", theme.text.subdued));
    } else if let Some(error) = overlay.error() {
        said.extend(wrapped_lines(error, width, theme.feedback.error));
    }
    let heading = wrapped_lines(
        &heading,
        width,
        theme.text.primary.add_modifier(Modifier::BOLD),
    );
    // While a removal is asked for, all that gives way does so to the asking.
    let mut above = [
        Part {
            gives_way: u8::from(asked.is_some()) * 3,
            lines: serve_identity_lines(state, width, theme),
        },
        Part {
            gives_way: 2,
            lines: {
                let mut lines = serving_lines(state, width, theme);
                for (_, detail) in state
                    .model
                    .access_reading()
                    .outstanding(shaman_client_model::access::OfferRoute::Terminal)
                {
                    lines.extend(wrapped_lines(&detail, width, theme.text.subdued));
                }
                lines
            },
        },
        Part {
            gives_way: u8::from(asked.is_some()) * 4,
            lines: invite_lines(state, width, theme),
        },
        Part {
            // Keep the selected peer and ordinary invite controls in short terminals.
            gives_way: 5,
            lines: state
                .model
                .private_invite(state.invite_now())
                .filter(|_| overlay.showing_invite())
                .and_then(|i| {
                    state
                        .model
                        .interactive_offers(i.serial, state.invite_now())
                        .err()
                })
                .map_or_else(Vec::new, |reason| {
                    wrapped_lines(reason, width, theme.text.subdued)
                }),
        },
        Part {
            gives_way: 1,
            lines: heading,
        },
    ];
    let keys = peers_keys(state, asked.is_some(), width, theme);
    let least = groups
        .get(selected.unwrap_or_default())
        .map_or(0, |group| group.len());
    fit(
        &mut above,
        height.saturating_sub(said.len() + keys.len() + least),
    );
    let mut lines = above
        .into_iter()
        .flat_map(|part| part.lines)
        .collect::<Vec<_>>();
    let capacity = height.saturating_sub(lines.len() + said.len() + keys.len());
    let entries = groups
        .iter()
        .map(|group| WindowEntry::focusable(group.len()))
        .collect::<Vec<_>>();
    let shown = overlay.window().settle(&entries, capacity, selected);
    lines.extend(
        groups
            .into_iter()
            .skip(shown.start)
            .take(shown.len())
            .flatten()
            .take(capacity),
    );
    lines.extend(said);
    lines.extend(keys);
    lines
}

/// How Serving stands: actual TCP listener state (no UDP claims in Phase 1),
/// LAN discovery state (never exposing discovery material), configured
/// hostnames, and the Relays it is reached through.
fn serving_lines(state: &TuiState, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    if !state.settings().serving.enabled {
        return wrapped_lines(
            &format!(
                "Serving is off, so no peer can connect. {}. {}",
                state.model.serving_status(),
                state.model.serving_ways()
            ),
            width,
            theme.text.subdued,
        );
    }
    let ways = state.serve_ways();
    let relays = ways
        .relays
        .held_relays()
        .iter()
        .filter(|relay| relay.serve_through && relay.state == RelayState::LoggedIn)
        .map(|relay| relay.address.as_str())
        .collect::<Vec<_>>();
    let through = match relays.as_slice() {
        [] => String::new(),
        [relay] => format!(" · through {relay}"),
        relays => format!(" · through {} relays", relays.len()),
    };
    let (said, style) = match ways.listener {
        ListenerState::Open { address } if ways.listener.reachable_by_others() => (
            format!("Serving is on · listening on TCP {address}{through}"),
            theme.feedback.success,
        ),
        ListenerState::Open { address } => (
            format!(
                "Serving is on · listening on TCP {address}, where only this machine can reach \
                 it{through}"
            ),
            theme.feedback.warning,
        ),
        ListenerState::Off => (
            format!("Serving is on · its listener is off{through}"),
            if relays.is_empty() {
                theme.feedback.warning
            } else {
                theme.feedback.success
            },
        ),
        ListenerState::Failed { reason } => (
            format!("Serving is on, and its TCP listener is not listening: {reason}{through}"),
            theme.feedback.error,
        ),
    };
    let mut lines = wrapped_lines(&said, width, style);
    // The actual listener is already named above. Keep the peer list
    // visible in narrow terminals by avoiding a second copy of it.
    let mut status = state.model.serving_status();
    let enabled = state.model.serving_review().relays;
    if !enabled.is_empty() {
        status.push_str(&format!(" · Enabled relays {}", enabled.join(", ")));
    }
    lines.extend(wrapped_lines(&status, width, theme.text.subdued));
    lines.extend(wrapped_lines(
        shaman_client_model::identity_step::STOP_EFFECTS,
        width,
        theme.text.subdued,
    ));
    let udp_summary = match &state.serving_udp_listener {
        crate::protocol::UdpBindStatus::Open { .. } => Some((
            format!("UDP listener: {}", state.serving_udp_listener.words()),
            theme.text.subdued,
        )),
        crate::protocol::UdpBindStatus::Off => None,
        crate::protocol::UdpBindStatus::Failed { .. } => Some((
            format!("UDP listener: {}", state.serving_udp_listener.words()),
            theme.feedback.warning,
        )),
    };
    if let Some((udp_line, udp_style)) = udp_summary {
        lines.extend(wrapped_lines(&udp_line, width, udp_style));
    }
    for warning in &state.serving_forwarding_warnings {
        lines.extend(wrapped_lines(
            &format!("Warning: {}", warning.message()),
            width,
            theme.feedback.warning,
        ));
    }
    let discovery = ServingDiscoveryState::of(
        &state.settings().serving,
        ways.listener,
        Some(state.model.peers().len()),
        true,
    );
    let mut meta = format!("LAN discovery: {}", discovery.words());
    if !state.settings().serving.hostnames.is_empty() {
        meta.push_str(&format!(
            " · hostnames: {}",
            state.settings().serving.hostnames.join(", ")
        ));
    }
    lines.extend(wrapped_lines(&meta, width, theme.text.subdued));
    lines
}

/// What the picker says first where beginning its Invite turned Serving on: that
/// it did, whom that lets in at once, and that going back leaves it so.
pub(super) fn turned_on_lines(state: &TuiState, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    if !state.serve_overlay.turned_serving_on() || !state.settings().serving.enabled {
        return Vec::new();
    }
    let let_in = match state.model.peers().len() {
        0 => String::new(),
        1 => ", so the peer paired with it can connect".to_owned(),
        count => format!(", so the {count} peers paired with it can connect"),
    };
    wrapped_lines(
        &format!(
            "Serving was off and is now on{let_in}. Going back leaves it on; /settings turns it off"
        ),
        width,
        theme.feedback.warning,
    )
}

/// The Invite this Client issued, with its short code and what it lets whoever
/// redeems it do, or what became of it; or that another stands.
fn invite_lines(state: &TuiState, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let overlay = &state.serve_overlay;
    let another = || {
        if overlay.another_stands(&state.model, state.invite_now()) {
            let mut lines = wrapped_lines(
                "An invite not shown here still stands; issuing another replaces it",
                width,
                theme.text.subdued,
            );
            if let Some(terms) = state.model.live_terms(state.invite_now())
                && let Some(live) = &state.model.access_reading().invite.live
            {
                let time = shaman_client_model::invite_ways::remaining(
                    live.expires_at,
                    state.invite_now(),
                );
                lines.extend(wrapped_lines(
                    &format!("{terms} · {time} · Only the issuing client can copy it."),
                    width,
                    theme.text.primary,
                ));
                if let Some(warning) = state.model.invite_warning(state.invite_now()) {
                    lines.extend(wrapped_lines(warning, width, theme.feedback.warning));
                }
            }
            lines
        } else {
            Vec::new()
        }
    };
    let invite = state.model.private_invite(state.invite_now());
    if !overlay.showing_invite() {
        return another();
    };
    let bold = |style: Style| style.add_modifier(Modifier::BOLD);
    let ended = overlay.invite_ended(state.invite_now());
    if ended.is_none() && invite.is_none() {
        return another();
    }
    let mut lines = match (ended, overlay.paired()) {
        (Some(_), Some(peer)) => wrapped_lines(
            &format!("Paired with {}", peer.name),
            width,
            bold(theme.feedback.success),
        ),
        (Some(_), None) => wrapped_lines(
            "This invite no longer works",
            width,
            bold(theme.feedback.error),
        ),
        (None, _) => {
            let access = overlay
                .shown_grant()
                .map(|grant| format!(" · {}", grant.summary()))
                .unwrap_or_default();
            wrapped_lines(
                &format!(
                    "Fresh invite{access} · {}",
                    shaman_client_model::invite_ways::lifetime(
                        invite.expect("live copy"),
                        state.invite_now()
                    )
                ),
                width,
                bold(theme.text.primary),
            )
        }
    };
    // The issuer's heading already names the grant and ceiling. Keep room
    // for the selected peer even in a short terminal.
    if ended.is_none()
        && let Some(invite) = invite
    {
        let ways = invite
            .ways
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        lines.extend(wrapped_lines(&ways, width, theme.text.primary));
    }
    // An Invite that has ended is not on the screen to be read or selected.
    if ended.is_none()
        && let Some(warning) = state.model.invite_warning(state.invite_now())
    {
        lines.extend(wrapped_lines(warning, width, theme.feedback.warning));
    }
    if ended.is_none()
        && let Some(note) = &state.model.issuance().message
    {
        lines.extend(wrapped_lines(note, width, theme.text.primary));
    }
    if ended.is_none()
        && state.model.issuance().revealed
        && let Some(invite) = invite
    {
        for entry in shaman_client_model::invite_ways::issued_details(invite).lines() {
            lines.extend(wrapped_lines(entry, width, theme.text.subdued));
        }
    }
    lines.extend(wrapped_lines(
        ended.map_or(
            if state.model.issuance().revealed {
                invite.map_or("", |i| i.invite.0.as_str())
            } else {
                "t show invite to copy manually"
            },
            |ended| ended.said(),
        ),
        width,
        theme.text.primary,
    ));
    lines
}

/// The keys the view takes as it stands. With a removal armed every key but one
/// puts it down.
fn peers_keys(state: &TuiState, armed: bool, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let overlay = &state.serve_overlay;
    let peers = state.model.peers();
    if armed {
        let confirm = match overlay.removes_every() {
            true if peers.is_empty() => "X confirm ending pending access".to_owned(),
            true => format!("X confirm removing all {}", peers.len()),
            false if overlay.ending_invite() => "d confirm ending invite".to_owned(),
            false => "x confirm removal".to_owned(),
        };
        return key_lines(
            &[&confirm, "any other key cancels"],
            width,
            theme.text.primary,
        );
    }
    let serving = state.settings().serving.enabled;
    let live = overlay.showing_invite()
        && state.model.private_invite(state.invite_now()).is_some()
        && overlay.invite_ended(state.invite_now()).is_none();
    let stale = live && state.model.invite_warning(state.invite_now()).is_some();
    let keys = [
        (peers.len() > 1, "↑↓ choose peer"),
        (!peers.is_empty(), "Enter edit access"),
        (
            !peers.is_empty(),
            if state.serve_peer_details_open {
                "v hide details"
            } else {
                "v details"
            },
        ),
        (true, "m invite a phone"),
        (serving, "i issue invite"),
        (!serving, "i review serving and invite"),
        (live, "Ctrl+C copy invite"),
        (live && state.model.issuance().revealed, "t hide invite"),
        (live, "q QR code"),
        (stale, "r regenerate invite"),
        (
            !stale && state.model.live_serial(state.invite_now()).is_some(),
            "r review replacement",
        ),
        (!peers.is_empty(), "x remove"),
        (!state.model.inbound_review().is_empty(), "X remove all"),
        (
            state.model.live_serial(state.invite_now()).is_some(),
            "d end invite",
        ),
        (
            overlay.can_open_interactive(
                state.settings().interactive_pairing,
                state.invite_now(),
                &state.model,
            ),
            "p interactive pairing",
        ),
        (
            state.local_identity_fingerprint().is_some(),
            if state.serve_fingerprint_revealed {
                "f hide fingerprint"
            } else {
                "f fingerprint"
            },
        ),
        (serving, "o turn off serving"),
        (true, "Esc close"),
    ]
    .into_iter()
    .filter_map(|(offered, key)| offered.then_some(key))
    .collect::<Vec<_>>();
    key_lines(&keys, width, theme.text.subdued)
}

/// A Peer's entry: the name it gave itself, by which what a Sidekick on it
/// sends here is attributed, and whether it is connected; then what it may do,
/// enough of its fingerprint to tell it by and when it paired; then what to do
/// about its being too old, where it is.
fn peer_lines(
    peer: &Peer,
    now: SessionTimestamp,
    selected: bool,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let reading = PeerReading::of(peer, now);
    let mark = if selected { "› " } else { "  " };
    let style = if selected {
        theme.selection.focused
    } else {
        theme.text.primary
    };
    // A Peer that gave no name is known by its fingerprint alone.
    let name = if peer.name == peer.fingerprint {
        reading.fingerprint
    } else {
        reading.name
    };
    let name = truncate_to_width(
        &format!("{mark}{name}"),
        usize::from(width).saturating_sub(" · ".len() + reading.seen.len()),
    );
    let standing = if reading.connected {
        theme.feedback.success
    } else {
        theme.text.subdued
    };
    let standing_text = if reading.connected && !reading.active_paths.is_empty() {
        format!(" · {} ({})", reading.seen, reading.active_paths.join(", "))
    } else {
        format!(" · {}", reading.seen)
    };
    let mut lines = vec![Line::from(vec![
        Span::styled(name, style.add_modifier(Modifier::BOLD)),
        Span::styled(standing_text, standing),
    ])];
    let beneath = |text: &str, style: Style| {
        wrapped_lines(text, width.saturating_sub(2), style)
            .into_iter()
            .map(|mut line| {
                line.spans.insert(0, Span::raw("  "));
                line
            })
            .collect::<Vec<_>>()
    };
    let detail = [
        reading.access.as_deref(),
        Some(reading.fingerprint),
        reading.paired.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    lines.extend(beneath(&detail, theme.text.subdued));
    // A Peer refused as too old keeps its Pairing, which its update heals.
    if let Some(behind) = reading.behind {
        lines.extend(beneath(behind, theme.feedback.warning));
    }
    lines
}

/// The editor of a Grant: a row for the whole of it, one for each Capability
/// and one for the Posture Ceiling, with what the row the keys are on means,
/// what saving it does at once, and why it was not saved.
pub(super) fn grant_editor_lines(
    state: &TuiState,
    editor: GrantEditorView<'_>,
    area: Rect,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let width = area.width.saturating_sub(2);
    let height = usize::from(area.height.saturating_sub(2));
    let whose = editor.peer_id.map(|id| {
        state
            .model
            .peers()
            .iter()
            .find(|peer| peer.id == id)
            .map_or("this peer", |peer| peer.name.as_str())
    });
    let heading = whose.map_or_else(
        || "What whoever redeems the invite may do here".to_owned(),
        |name| format!("What {name} may do here"),
    );
    let about = GrantRow::ALL[editor.focus.index()]
        .words(editor.draft)
        .about;
    let enter_hint = if editor.edit.is_some_and(|edit| edit.needs_review()) {
        "Enter review"
    } else if editor.network_read_review_armed {
        "Enter confirm"
    } else if editor.network_read_review.is_some() {
        "Enter review"
    } else if whose.is_some() {
        "Enter save"
    } else {
        "Enter keep"
    };
    let keys = if editor.saving {
        vec![Line::styled("Saving…", theme.text.subdued)]
    } else if editor.edit.is_some_and(|edit| edit.confirming()) {
        let choices = if editor.confirm_selected {
            "Cancel   › Confirm changes"
        } else {
            "› Cancel   Confirm changes"
        };
        key_lines(
            &[
                choices,
                "←→ choose",
                if editor.confirm_selected {
                    "Enter confirm"
                } else {
                    "Enter cancel"
                },
            ],
            width,
            theme.text.primary,
        )
    } else if editor.network_read_review_armed {
        key_lines(&[enter_hint, "Esc cancel"], width, theme.text.subdued)
    } else {
        key_lines(
            &["↑↓ move", "←→ or Space change", enter_hint, "Esc cancel"],
            width,
            theme.text.subdued,
        )
    };
    let mut said = Vec::new();
    if let Some(warning) = editor.draft.warning() {
        said.extend(wrapped_lines(warning, width, theme.feedback.warning));
    }
    if let Some(refusal) = editor.refusal {
        said.extend(wrapped_lines(refusal, width, theme.feedback.error));
    }
    let review_lines = editor
        .edit
        .map(|edit| edit.review())
        .filter(|text| !text.is_empty())
        .map(|text| wrapped_lines(&text, width, theme.text.subdued))
        .unwrap_or_default();
    if let Some(review) = editor.network_read_review {
        said.extend(wrapped_lines(
            review.heading,
            width,
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        said.extend(wrapped_lines(review.explanation, width, theme.text.subdued));
        let eligible_summary = shaman_client_model::paired_peers::eligible_relationships_summary(
            state.model.peers(),
            state.connect_overlay.remotes(),
        );
        let eligible_lines = wrapped_lines(&eligible_summary, width, theme.text.primary);
        let disclosure_lines = wrapped_lines(review.disclosure_note, width, theme.text.subdued);
        let armed_lines = if editor.network_read_review_armed {
            wrapped_lines(
                "Press Enter again to confirm granting network read access.",
                width,
                theme.feedback.warning,
            )
        } else {
            Vec::new()
        };
        if said.len()
            + review_lines.len()
            + eligible_lines.len()
            + disclosure_lines.len()
            + armed_lines.len()
            + keys.len()
            <= height
        {
            said.extend(eligible_lines);
        }
        said.extend(disclosure_lines);
        said.extend(armed_lines);
    }
    if whose.is_none() && editor.network_read_review.is_none() {
        let presets = wrapped_lines(
            shaman_client_model::invite_ways::PRESETS,
            width,
            theme.text.subdued,
        );
        if presets.len() + said.len() + keys.len() + 4 <= height {
            said.extend(presets);
        }
    }
    // Keep at least the start of the change summary and the keys on short terminals.
    let room = height.saturating_sub(keys.len());
    let summary = review_lines
        .len()
        .min(room.saturating_sub(said.len()).max(1));
    said.truncate(room.saturating_sub(summary));
    said.extend(review_lines.into_iter().take(summary));
    let mut around = [
        Part {
            gives_way: 1,
            lines: wrapped_lines(
                &heading,
                width,
                theme.text.primary.add_modifier(Modifier::BOLD),
            ),
        },
        Part {
            gives_way: 2,
            lines: wrapped_lines(about, width, theme.text.subdued),
        },
    ];
    // Every row before what either says of them, and one row at the least.
    let fixed = said.len() + keys.len();
    fit(
        &mut around,
        height.saturating_sub(
            fixed
                + if whose.is_none() {
                    3
                } else {
                    GrantRow::ALL.len() + 1
                },
        ),
    );
    let [heading, about] = around.map(|part| part.lines);
    let capacity = height.saturating_sub(heading.len() + about.len() + fixed);
    // A heading the keys step over leads the Capabilities.
    let mut entries = Vec::new();
    let mut rows = Vec::new();
    let mut focused_entry = 0;
    for (index, row) in GrantRow::ALL.into_iter().enumerate() {
        let capability = matches!(row, GrantRow::Capability(_));
        if capability && matches!(GrantRow::ALL[index - 1], GrantRow::Choice) {
            entries.push(WindowEntry::passive(1));
            rows.push(Line::styled(format!("  {ALLOWED}"), theme.text.subdued));
        }
        let focused = index == editor.focus.index();
        if focused {
            focused_entry = entries.len();
        }
        let mark = if focused { "› " } else { "  " };
        let indent = if capability { "  " } else { "" };
        entries.push(WindowEntry::ROW);
        rows.push(Line::styled(
            truncate_to_width(
                &format!("{mark}{indent}{}", row.words(editor.draft).row),
                usize::from(width),
            ),
            if focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ));
    }
    let shown = state
        .serve_overlay
        .window()
        .settle(&entries, capacity, Some(focused_entry));
    let mut lines = heading;
    lines.extend(rows.drain(shown));
    lines.extend(about);
    lines.extend(said);
    lines.extend(keys);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_gives_way_goes_whole_and_first_what_gives_way_soonest() {
        let part = |gives_way, rows| Part {
            gives_way,
            lines: vec![Line::default(); rows],
        };
        let left = |room| {
            let mut parts = [part(1, 2), part(0, 2), part(2, 3)];
            fit(&mut parts, room);
            parts.map(|part| part.lines.len())
        };
        assert_eq!(left(7), [2, 2, 3]);
        assert_eq!(left(6), [2, 2, 0]);
        assert_eq!(left(3), [0, 2, 0]);
        assert_eq!(left(0), [0, 2, 0], "what never gives way stays");
    }
}
