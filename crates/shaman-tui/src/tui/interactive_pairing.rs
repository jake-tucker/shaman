//! Terminal presentation of the shared exchange.
use super::render::{key_lines, wrapped_lines};
use crate::{protocol::interactive_pairing::*, theme::Theme};
use ratatui::{style::Modifier, text::Line};
pub(super) use shaman_client_model::exchange::*;
use std::time::Instant;
#[cfg(test)]
use {std::time::Duration, uuid::Uuid};
pub(super) trait RenderExchange {
    fn render_lines(&self, now: Instant, width: u16, theme: &Theme) -> Vec<Line<'static>>;
}
impl RenderExchange for DesktopInteractiveSession {
    /// Renders `/serve`'s interactive pairing view with zero stale code display.
    fn render_lines(&self, now: Instant, width: u16, theme: &Theme) -> Vec<Line<'static>> {
        let bold = theme.text.primary.add_modifier(Modifier::BOLD);
        let mut lines = vec![
            Line::styled("Sending invite", bold),
            Line::styled(
                format!("Role: {}", InteractivePairingRole::DesktopServer.label()),
                theme.text.subdued,
            ),
        ];
        match &self.phase {
            DesktopInteractivePhase::Opening { offered_relays } => {
                lines.extend(wrapped_lines(
                    &format!("Offered relays: {}", offered_relays.join(", ")),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step: opening interactive pairing…",
                    width,
                    theme.text.primary,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::AwaitingPeer {
                offered_relays,
                deadline,
                ..
            } => {
                let left = deadline.saturating_duration_since(now);
                let remaining = format_countdown(left);
                if let Some(warning) = time_warning(left) {
                    lines.push(Line::styled(warning, theme.feedback.warning));
                }
                lines.extend(wrapped_lines(
                    &format!("Offered relays: {}", offered_relays.join(", ")),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    &format!("Step: waiting for the other machine · Time remaining: {remaining}"),
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    "Open /pair on the other machine and choose this server through a shared \
                     relay.",
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::Handshaking {
                selected_relay,
                deadline,
                ..
            } => {
                let left = deadline.saturating_duration_since(now);
                let remaining = format_countdown(left);
                if let Some(warning) = time_warning(left) {
                    lines.push(Line::styled(warning, theme.feedback.warning));
                }
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    &format!("Step: verifying connection · Time remaining: {remaining}"),
                    width,
                    theme.text.primary,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::ShowingFirstCode {
                selected_relay,
                d_to_l_code,
                deadline,
                typed,
                error,
                submitting,
                ..
            } => {
                let left = deadline.saturating_duration_since(now);
                let remaining = format_countdown(left);
                if let Some(warning) = time_warning(left) {
                    lines.push(Line::styled(warning, theme.feedback.warning));
                }
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay} · Time remaining: {remaining}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step 1 of 2 · Type this code on the other machine's Shaman screen:",
                    width,
                    theme.text.primary,
                ));
                lines.push(Line::styled(d_to_l_code.as_str().to_owned(), bold));
                lines.extend(wrapped_lines(
                    "Step 2 of 2 · Type the eight-character code shown on that screen:",
                    width,
                    theme.text.primary,
                ));
                let field = if *submitting {
                    "Verifying…".to_owned()
                } else if typed.is_empty() {
                    "▏".to_owned()
                } else {
                    typed.display_upper()
                };
                lines.push(Line::styled(field, theme.text.primary));
                if let Some(error) = error {
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.extend(key_lines(
                    &["Enter verify code", "Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::UncertainDelivery => {
                lines.extend(wrapped_lines(
                    shaman_client_model::interactive::UNCERTAIN,
                    width,
                    theme.feedback.warning.add_modifier(Modifier::BOLD),
                ));
                lines.extend(key_lines(
                    &["r create replacement", "c cancel invite", "Esc keep invite"],
                    width,
                    theme.text.subdued,
                ));
            }
            DesktopInteractivePhase::Closed { reason, notice } => {
                let style = if *reason == InteractiveDesktopCloseReason::Delivered {
                    theme.feedback.success
                } else {
                    theme.feedback.error
                };
                lines.extend(wrapped_lines(notice, width, style));
                if !self.sent() {
                    lines.extend(wrapped_lines(
                        shaman_client_model::interactive::FRESH_CODES,
                        width,
                        theme.text.primary,
                    ));
                    lines.extend(key_lines(
                        &["r Start new attempt"],
                        width,
                        theme.text.subdued,
                    ));
                }
                lines.extend(key_lines(&["Esc back"], width, theme.text.subdued));
            }
        }
        lines
    }
}
impl RenderExchange for LaptopInteractiveSession {
    /// Renders `/pair`'s interactive pairing screen with zero peer-controlled
    /// text in instructions and zero stale code display.
    fn render_lines(&self, now: Instant, width: u16, theme: &Theme) -> Vec<Line<'static>> {
        let bold = theme.text.primary.add_modifier(Modifier::BOLD);
        let mut lines = vec![
            Line::styled("Receiving invite", bold),
            Line::styled(
                format!("Role: {}", InteractivePairingRole::LaptopClient.label()),
                theme.text.subdued,
            ),
        ];
        match &self.phase {
            LaptopInteractivePhase::ChoosingRelay => {
                lines.extend(wrapped_lines(
                    "Step: choose the shared relay for this pairing attempt",
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                for (index, relay) in self.available_relays.iter().enumerate() {
                    let chosen = index == self.selected_relay_index;
                    let mark = if chosen { "› " } else { "  " };
                    let style = if chosen {
                        theme.selection.focused
                    } else {
                        theme.text.primary
                    };
                    lines.push(Line::styled(format!("{mark}{relay}"), style));
                }
                lines.extend(key_lines(
                    &["↑↓ choose relay", "Enter connect", "Esc back"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::Handshaking { selected_relay, .. } => {
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step: connecting and verifying over the selected relay…",
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::AwaitingFirstCode {
                selected_relay,
                deadline,
                typed,
                error,
                submitting,
                ..
            } => {
                lines.extend(wrapped_lines(
                    shaman_client_model::interactive::EARLY_EXPIRY,
                    width,
                    theme.text.subdued,
                ));
                let left = deadline.saturating_duration_since(now);
                let remaining = format_countdown(left);
                if let Some(warning) = time_warning(left) {
                    lines.push(Line::styled(warning, theme.feedback.warning));
                }
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay} · Time remaining: {remaining}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step 1 of 2 · Type the eight-character code shown on the serving machine's \
                     screen:",
                    width,
                    theme.text.primary,
                ));
                let field = if *submitting {
                    "Verifying…".to_owned()
                } else if typed.is_empty() {
                    "▏".to_owned()
                } else {
                    typed.display_upper()
                };
                lines.push(Line::styled(field, theme.text.primary));
                if let Some(error) = error {
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.extend(key_lines(
                    &["Enter verify code", "Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::ShowingSecondCode {
                selected_relay,
                l_to_d_code,
                deadline,
                ..
            } => {
                lines.extend(wrapped_lines(
                    shaman_client_model::interactive::EARLY_EXPIRY,
                    width,
                    theme.text.subdued,
                ));
                let left = deadline.saturating_duration_since(now);
                let remaining = format_countdown(left);
                if let Some(warning) = time_warning(left) {
                    lines.push(Line::styled(warning, theme.feedback.warning));
                }
                lines.extend(wrapped_lines(
                    &format!("Relay: {selected_relay} · Time remaining: {remaining}"),
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    DIRECT_TRANSFER_INSTRUCTION,
                    width,
                    theme.text.subdued,
                ));
                lines.extend(wrapped_lines(
                    "Step 2 of 2 · Type this code on the serving machine's Shaman screen, then \
                     wait here for the invite:",
                    width,
                    theme.text.primary,
                ));
                lines.push(Line::styled(l_to_d_code.as_str().to_owned(), bold));
                lines.extend(key_lines(
                    &["Esc Cancel attempt"],
                    width,
                    theme.text.subdued,
                ));
            }
            LaptopInteractivePhase::Closed { reason, notice } => {
                let style = if *reason == InteractiveLaptopCloseReason::Delivered {
                    theme.feedback.success
                } else {
                    theme.feedback.error
                };
                lines.extend(wrapped_lines(notice, width, style));
                if *reason != InteractiveLaptopCloseReason::Delivered {
                    lines.extend(wrapped_lines(
                        shaman_client_model::interactive::FRESH_CODES,
                        width,
                        theme.text.primary,
                    ));
                    lines.extend(key_lines(&["r Try again"], width, theme.text.subdued));
                }
                if self.can_choose_another_relay() {
                    lines.extend(key_lines(
                        &["Ctrl+Y Choose another relay"],
                        width,
                        theme.text.subdued,
                    ));
                }
                lines.extend(key_lines(&["Esc Paste invite"], width, theme.text.subdued));
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

    fn rendered_text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn desktop_screen_shows_role_relay_step_countdown_hides_answer_and_clears_on_close() {
        let now = Instant::now();
        let theme = Theme::system();
        let mut session = DesktopInteractiveSession::opening(
            Uuid::new_v4(),
            vec!["https://relay.example.com".to_owned()],
        );
        session.apply_state(
            InteractiveDesktopState::ShowingFirstCode {
                role: InteractivePairingRole::DesktopServer,
                selected_relay: "https://relay.example.com".to_owned(),
                d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                remaining_ms: 95_000,
            },
            now,
        );
        let text = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(text.contains("serving server (issuing invite)"), "{text}");
        assert!(text.contains("https://relay.example.com"), "{text}");
        assert!(text.contains("01:35"), "{text}");
        assert!(text.contains("K7QF-2MXP"), "{text}");
        assert!(text.contains(DIRECT_TRANSFER_INSTRUCTION), "{text}");
        assert!(!text.to_lowercase().contains("approve"), "{text}");
        assert!(!text.to_lowercase().contains("codes match"), "{text}");

        // Malformed input stays local without echoing and without extending deadline.
        session.insert_text("0000-0000");
        assert!(session.submit_code().is_none());
        let after_bad =
            rendered_text(&session.render_lines(now + Duration::from_secs(10), 80, &theme));
        assert!(after_bad.contains("never use 0, O, 1 or I"), "{after_bad}");
        assert!(
            after_bad.contains("01:25"),
            "countdown must not extend: {after_bad}"
        );

        // Closing clears displayed code completely (no stale display).
        session.apply_state(
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::WrongCode,
            },
            now + Duration::from_secs(12),
        );
        let closed =
            rendered_text(&session.render_lines(now + Duration::from_secs(12), 80, &theme));
        assert!(
            !closed.contains("K7QF-2MXP"),
            "stale code must not stay displayed: {closed}"
        );
        assert!(
            !closed.contains("01:25"),
            "stale countdown must not stay displayed: {closed}"
        );
        assert!(!format!("{session:?}").contains("K7QF"));
    }

    #[test]
    fn desktop_uncertain_delivery_clears_code_and_offers_replacement_review() {
        let now = Instant::now();
        let theme = Theme::system();
        let mut session = DesktopInteractiveSession::opening(
            Uuid::new_v4(),
            vec!["https://relay.example.com".to_owned()],
        );
        session.apply_state(
            InteractiveDesktopState::ShowingFirstCode {
                role: InteractivePairingRole::DesktopServer,
                selected_relay: "https://relay.example.com".to_owned(),
                d_to_l_code: RedactedInteractiveCode::new("K7QF-2MXP"),
                remaining_ms: 60_000,
            },
            now,
        );
        session.apply_submit_answer(InteractiveDesktopSubmitAnswer::Ok {
            outcome: InteractiveDesktopSubmitOutcome::UncertainDelivery,
        });
        assert!(session.is_uncertain_delivery());
        let text = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(!text.contains("K7QF-2MXP"), "code must be cleared: {text}");
        assert!(text.contains("uncertain"), "{text}");
        assert!(text.contains("r create replacement"), "{text}");

        // Late generic Closed/Cancelled/ProtocolError answers must NOT overwrite UncertainDelivery!
        session.apply_state(
            InteractiveDesktopState::Closed {
                reason: InteractiveDesktopCloseReason::Disconnected,
            },
            now,
        );
        session.apply_submit_answer(InteractiveDesktopSubmitAnswer::Err {
            error: InteractiveCodeSubmitError::Closed {
                notice: "connection closed".to_owned(),
            },
        });
        session.apply_cancel_answer(InteractiveDesktopCancelAnswer::Ok {
            outcome: InteractiveDesktopCancelOutcome::CancelledBeforeRelease,
        });
        session.apply_cancel_answer(InteractiveDesktopCancelAnswer::Err {
            error: InteractiveCodeSubmitError::Closed {
                notice: "cancelled".to_owned(),
            },
        });
        assert!(session.is_uncertain_delivery());
        let still_uncertain = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(
            still_uncertain.contains("r create replacement"),
            "{still_uncertain}"
        );
    }

    #[test]
    fn laptop_screen_hides_both_codes_in_step_1_reveals_second_only_in_step_2_and_clears_on_close()
    {
        let now = Instant::now();
        let theme = Theme::system();
        let mut session = LaptopInteractiveSession::begin(
            "ab".repeat(32),
            vec!["https://relay.example.com".to_owned()],
        );

        session.apply_state(
            InteractiveLaptopState::AwaitingFirstCode {
                role: InteractivePairingRole::LaptopClient,
                selected_relay: "https://relay.example.com".to_owned(),
                remaining_ms: 120_000,
            },
            now,
        );
        let step1 = rendered_text(&session.render_lines(now, 80, &theme));
        assert!(
            step1.contains("pairing client (receiving invite)"),
            "{step1}"
        );
        assert!(step1.contains("https://relay.example.com"), "{step1}");
        assert!(step1.contains("02:00"), "{step1}");
        assert!(step1.contains("Step 1 of 2"), "{step1}");
        assert!(!step1.contains("WXYZ-2345"), "{step1}");

        // Malformed input stays local without spending attempt or extending countdown.
        session.insert_text("ABCD");
        assert!(session.submit_code().is_none());
        let step1_err =
            rendered_text(&session.render_lines(now + Duration::from_secs(5), 80, &theme));
        assert!(step1_err.contains("eight characters"), "{step1_err}");
        assert!(step1_err.contains("01:55"), "{step1_err}");

        // Step 2 reveals L -> D only after local check.
        session.apply_state(
            InteractiveLaptopState::ShowingSecondCode {
                role: InteractivePairingRole::LaptopClient,
                selected_relay: "https://relay.example.com".to_owned(),
                l_to_d_code: RedactedInteractiveCode::new("WXYZ-2345"),
                remaining_ms: 110_000,
            },
            now + Duration::from_secs(10),
        );
        let step2 = rendered_text(&session.render_lines(now + Duration::from_secs(10), 80, &theme));
        assert!(step2.contains("Step 2 of 2"), "{step2}");
        assert!(step2.contains("WXYZ-2345"), "{step2}");
        assert!(!step2.to_lowercase().contains("approve"), "{step2}");
        assert!(!format!("{session:?}").contains("WXYZ"));

        // Closing clears displayed code immediately.
        session.apply_state(
            InteractiveLaptopState::Closed {
                reason: InteractiveLaptopCloseReason::FeatureDisabled,
            },
            now + Duration::from_secs(15),
        );
        let closed =
            rendered_text(&session.render_lines(now + Duration::from_secs(15), 80, &theme));
        assert!(!closed.contains("WXYZ-2345"), "{closed}");
        assert!(
            closed.contains("turned off in Experimental settings"),
            "{closed}"
        );
    }
}
