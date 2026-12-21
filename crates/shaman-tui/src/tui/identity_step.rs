//! First-use identity step drawn directly inside a requesting TUI overlay
//! (`/serve`, `/pair`, `/connect`, `/relay`) without opening a separate modal
//! (ADR-0116, Spec #1130 "First use and custody", #1110 "Variant C, the step").
//!
//! Core guarantees:
//! - Drawn in the requesting overlay's own box under its title, headed
//!   `"This machine's identity"`.
//! - Never discards what the user typed or chose in the requesting overlay;
//!   resumes the held action automatically on success, and explains cancellation
//!   in place when cancelled with Esc.
//! - Live probe checklist folds into one quiet line once probing finishes.
//! - Acknowledges the wait at 2 seconds, and at 8 seconds explains that nothing
//!   has been created or changed and that Esc cancels.
//! - Hardware ML-DSA (87 or 65) skips any chooser and shows preparation only,
//!   followed by `"Identity kept in <actual store> (<algorithm>)"`.
//! - Hybrid is preselected without warning, explaining both keys must sign.
//! - Software alone asks `"Use software alone?"` with the actual storage risk:
//!   defaulting to Cancel beside hybrid, and to explicit acceptance when
//!   software alone is the only available choice.

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::render::{key_lines, wrapped_lines};
use crate::theme::Theme;
pub use shaman_client_model::identity_step::*;

pub(super) trait RenderStep {
    fn render_lines(&self, width: u16, theme: &Theme) -> Option<Vec<Line<'static>>>;
}
impl RenderStep for IdentityStep {
    /// Renders the step's lines to be drawn directly inside the requesting
    /// overlay's own box (never a separate modal).
    fn render_lines(&self, width: u16, theme: &Theme) -> Option<Vec<Line<'static>>> {
        let phase = self.phase()?;
        let bold = |style: Style| style.add_modifier(Modifier::BOLD);
        let mut lines = Vec::new();
        match phase {
            StepPhase::ConfirmServing(detail, _) => {
                lines.push(Line::styled(TURN_ON, bold(theme.text.primary)));
                lines.extend(wrapped_lines(detail, width, theme.feedback.warning));
                lines.extend(key_lines(
                    &["Enter turn on serving", "Esc cancel"],
                    width,
                    theme.text.primary,
                ));
            }
            StepPhase::Activating(_) => {
                lines.push(Line::styled("Turning on serving…", theme.text.subdued))
            }
            StepPhase::TurningOffServing => {
                lines.push(Line::styled("Turning serving off…", theme.text.subdued))
            }
            StepPhase::ReviewServing => {
                lines.push(Line::styled(HEADING, bold(theme.text.primary)));
                lines.extend(wrapped_lines(RESUME_WARNING, width, theme.feedback.warning));
                lines.push(Line::styled(
                    "o turn serving off first · Enter continue · Esc cancel",
                    theme.text.subdued,
                ));
            }
            StepPhase::Probing { checklist, elapsed } => {
                lines.push(Line::styled(HEADING, bold(theme.text.primary)));
                lines.push(Line::styled(
                    "Checking what this machine can use to keep its identity…",
                    theme.text.subdued,
                ));
                for row in checklist {
                    let style = match row.status {
                        ProbeRowStatus::Supported => theme.feedback.success,
                        ProbeRowStatus::Blocked | ProbeRowStatus::TimedOut => {
                            theme.feedback.warning
                        }
                        ProbeRowStatus::Pending
                        | ProbeRowStatus::Checking
                        | ProbeRowStatus::Unsupported => theme.text.subdued,
                    };
                    let text = match &row.detail {
                        Some(detail) => format!("{} {} — {detail}", row.status.glyph(), row.label),
                        None => format!("{} {}", row.status.glyph(), row.label),
                    };
                    lines.extend(wrapped_lines(&text, width, style));
                }
                if *elapsed >= LONG_WAIT_AT {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(
                        LONG_WAIT_NOTICE,
                        width,
                        theme.feedback.warning,
                    ));
                } else if *elapsed >= SLOW_WAIT_AT {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(SLOW_WAIT_NOTICE, width, theme.text.subdued));
                }
                lines.push(Line::default());
                lines.extend(key_lines(&["Esc cancel"], width, theme.text.subdued));
            }
            StepPhase::PreparingHardware {
                target,
                storage_label,
                folded_summary,
            } => {
                // Hardware ML-DSA shows preparation only — no chooser heading or choices.
                lines.extend(wrapped_lines(
                    &format!(
                        "Preparing this machine's identity in {storage_label} ({})…",
                        target.algorithm_label()
                    ),
                    width,
                    bold(theme.text.primary),
                ));
                lines.extend(wrapped_lines(folded_summary, width, theme.text.subdued));
            }
            StepPhase::ChooseHybrid {
                hybrid,
                software,
                unavailable_summary,
                folded_summary,
                selected,
                error,
            } => {
                lines.push(Line::styled(HEADING, bold(theme.text.primary)));
                lines.extend(wrapped_lines(folded_summary, width, theme.text.subdued));
                lines.push(Line::default());

                // Option 0: Hybrid (preselected, no warning, explains both must sign).
                let hybrid_focused = *selected == 0;
                let mark = if hybrid_focused { "› " } else { "  " };
                let title_style = if hybrid_focused {
                    bold(theme.selection.focused)
                } else {
                    bold(theme.text.primary)
                };
                lines.extend(wrapped_lines(
                    &format!("{mark}{}", hybrid.title),
                    width,
                    title_style,
                ));
                lines.extend(wrapped_lines(
                    &format!(
                        "  Two keys that must both sign: one {} keeps, one Shaman keeps. (P-256 \
                         with ML-DSA-65)",
                        hybrid.hardware_name
                    ),
                    width,
                    theme.text.subdued,
                ));

                // Option 1: Software alone (beside hybrid).
                if let Some(software) = software {
                    let sw_focused = *selected == 1;
                    let mark = if sw_focused { "› " } else { "  " };
                    let sw_style = if sw_focused {
                        bold(theme.selection.focused)
                    } else {
                        bold(theme.text.primary)
                    };
                    lines.extend(wrapped_lines(
                        &format!("{mark}{}", software.title),
                        width,
                        sw_style,
                    ));
                    lines.extend(wrapped_lines(
                        "  Keys may be extracted from a compromised machine. (ML-DSA-87)",
                        width,
                        theme.text.subdued,
                    ));
                }

                if let Some(unavailable) = unavailable_summary {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(unavailable, width, theme.text.subdued));
                }
                if let Some(error) = error {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.push(Line::default());
                lines.extend(key_lines(
                    &["↑↓ choose", "Enter confirm", "r check again", "Esc cancel"],
                    width,
                    theme.text.subdued,
                ));
            }
            StepPhase::ConfirmSoftware {
                software,
                unavailable_summary,
                folded_summary,
                on_accept,
                return_to_hybrid,
                error,
            } => {
                lines.push(Line::styled(HEADING, bold(theme.text.primary)));
                lines.extend(wrapped_lines(folded_summary, width, theme.text.subdued));
                lines.push(Line::default());
                lines.push(Line::styled(
                    SOFTWARE_QUESTION,
                    bold(theme.feedback.warning),
                ));
                lines.extend(wrapped_lines(
                    &format!("{} (ML-DSA-87)", software.title),
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(&software.risk, width, theme.feedback.warning));
                if let Some(unavailable) = unavailable_summary {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(unavailable, width, theme.text.subdued));
                }
                if let Some(error) = error {
                    lines.push(Line::default());
                    lines.extend(wrapped_lines(error, width, theme.feedback.error));
                }
                lines.push(Line::default());
                let accept = if *on_accept {
                    Span::styled("[ Use software alone ]", theme.selection.focused)
                } else {
                    Span::styled("  Use software alone  ", theme.text.primary)
                };
                let cancel = if !*on_accept {
                    Span::styled("[ Cancel ]", theme.selection.focused)
                } else {
                    Span::styled("  Cancel  ", theme.text.primary)
                };
                lines.push(Line::from(vec![accept, Span::raw("  "), cancel]));
                lines.push(Line::default());
                let esc = if return_to_hybrid.is_some() {
                    "Esc back"
                } else {
                    "Esc cancel"
                };
                lines.extend(key_lines(
                    &["←→ choose", "Enter confirm", "r check again", esc],
                    width,
                    theme.text.subdued,
                ));
            }
            StepPhase::Blocked {
                cause,
                remediation,
                folded_summary,
            } => {
                lines.push(Line::styled(HEADING, bold(theme.text.primary)));
                lines.extend(wrapped_lines(folded_summary, width, theme.text.subdued));
                lines.push(Line::default());
                lines.extend(wrapped_lines(cause, width, theme.feedback.error));
                if !remediation.is_empty() {
                    lines.extend(wrapped_lines(remediation, width, theme.text.primary));
                }
                lines.push(Line::default());
                lines.extend(key_lines(
                    &["r check again", "Esc cancel"],
                    width,
                    theme.text.subdued,
                ));
            }
            StepPhase::PreparingChosen {
                target,
                folded_summary,
                ..
            } => {
                lines.push(Line::styled(HEADING, bold(theme.text.primary)));
                lines.extend(wrapped_lines(folded_summary, width, theme.text.subdued));
                lines.push(Line::default());
                lines.extend(wrapped_lines(
                    &format!(
                        "Preparing this machine's identity ({})…",
                        target.algorithm_label()
                    ),
                    width,
                    theme.text.subdued,
                ));
            }
        }
        lines.extend(wrapped_lines(PURPOSE, width, theme.text.subdued));
        Some(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::SoftwareFallbackTier;
    use crate::theme::Theme;
    use std::time::Duration;

    fn rendered_text(step: &IdentityStep) -> String {
        let theme = Theme::system();
        step.render_lines(120, &theme)
            .expect("step open")
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|span| span.content)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn sample_checklist() -> Vec<ProbeRow> {
        vec![
            ProbeRow {
                label: "Hardware ML-DSA-87".to_owned(),
                status: ProbeRowStatus::Checking,
                detail: None,
            },
            ProbeRow {
                label: "Hybrid (hardware P-256 with ML-DSA-65)".to_owned(),
                status: ProbeRowStatus::Pending,
                detail: None,
            },
        ]
    }

    #[test]
    fn probing_acknowledges_wait_at_2s_and_explains_nothing_changed_with_esc_at_8s() {
        let mut step = IdentityStep::default();
        step.begin_probing(
            RequestingOverlay::Serve,
            IdentityUse::Serve,
            sample_checklist(),
        );
        let t0 = rendered_text(&step);
        assert!(t0.contains(HEADING));
        assert!(t0.contains("… Hardware ML-DSA-87"));
        assert!(!t0.contains(SLOW_WAIT_NOTICE));
        assert!(!t0.contains(LONG_WAIT_NOTICE));

        step.update_probe_progress(sample_checklist(), Duration::from_secs(2));
        let t2 = rendered_text(&step);
        assert!(t2.contains(SLOW_WAIT_NOTICE));
        assert!(!t2.contains(LONG_WAIT_NOTICE));

        step.update_probe_progress(sample_checklist(), Duration::from_secs(8));
        let t8 = rendered_text(&step);
        assert!(t8.contains(LONG_WAIT_NOTICE));
        assert!(t8.contains("Nothing has been created or changed"));
        assert!(t8.contains("Esc to cancel"));

        // Esc during probing cancels in place with no state change.
        assert_eq!(
            step.cancel(),
            IdentityStepAction::Cancelled {
                overlay: RequestingOverlay::Serve,
                explanation: CANCELLED_IN_PLACE,
            }
        );
        assert!(!step.is_open());
    }

    #[test]
    fn hardware_ml_dsa_skips_chooser_shows_preparation_only_and_reports_actual_store_and_algorithm()
    {
        let mut step = IdentityStep::default();
        step.begin_probing(
            RequestingOverlay::Relay,
            IdentityUse::RelayLogin("https://relay.example.com".to_owned()),
            sample_checklist(),
        );
        let action = step.finish_probe(FirstUseProbeResult::HardwareReady {
            target: FirstUseTarget::HardwareMlDsa87,
            storage_label: "the Secure Enclave".to_owned(),
            folded_summary: "Checked hardware: Secure Enclave supports ML-DSA-87".to_owned(),
        });
        assert_eq!(
            action,
            IdentityStepAction::Prepare(FirstUseTarget::HardwareMlDsa87)
        );
        let text = rendered_text(&step);
        assert!(
            text.contains("Preparing this machine's identity in the Secure Enclave (ML-DSA-87)")
        );
        assert!(!text.contains(SOFTWARE_QUESTION));
        assert!(!text.contains("↑↓ choose"));

        let completed = step
            .preparation_succeeded(None)
            .expect("completes preparation");
        assert_eq!(completed.overlay, RequestingOverlay::Relay);
        assert_eq!(
            completed.notice,
            "Identity kept in the Secure Enclave (ML-DSA-87)"
        );
        assert_eq!(
            completed.resume,
            IdentityUse::RelayLogin("https://relay.example.com".to_owned())
        );
        assert!(!step.is_open());
    }

    #[test]
    fn hybrid_is_preselected_without_warning_and_software_beside_it_defaults_to_cancel() {
        let mut step = IdentityStep::default();
        step.begin_probing(
            RequestingOverlay::Pair,
            IdentityUse::Redeem,
            sample_checklist(),
        );
        assert_eq!(
            step.finish_probe(FirstUseProbeResult::HybridStrongest {
                hybrid: HybridOption {
                    title: "Split between the TPM and Windows credential store".to_owned(),
                    hardware_name: "the TPM".to_owned(),
                },
                software: Some(SoftwareOption {
                    tier: SoftwareFallbackTier::System,
                    title: "In the Windows credential store alone".to_owned(),
                    risk: "Keys kept in the Windows credential store alone may be extracted."
                        .to_owned(),
                }),
                unavailable_summary: Some(
                    "This TPM does not support hardware ML-DSA yet.".to_owned()
                ),
                folded_summary: "Checked hardware: TPM found · no ML-DSA in hardware".to_owned(),
            }),
            IdentityStepAction::Nothing
        );

        let text = rendered_text(&step);
        assert!(text.contains(HEADING));
        assert!(text.contains("Checked hardware: TPM found · no ML-DSA in hardware"));
        assert!(text.contains("› Split between the TPM and Windows credential store"));
        assert!(text.contains("Two keys that must both sign"));
        assert!(text.contains("This TPM does not support hardware ML-DSA yet."));
        assert!(text.contains("↑↓ choose · Enter confirm · r check again · Esc cancel"));
        assert!(!text.contains(SOFTWARE_QUESTION));

        // Move to software alone and press Enter -> opens guarded question defaulting to Cancel!
        step.step_selection(1);
        assert_eq!(step.confirm(), IdentityStepAction::Nothing);
        let confirm_text = rendered_text(&step);
        assert!(confirm_text.contains(SOFTWARE_QUESTION));
        assert!(confirm_text.contains("[ Cancel ]"));
        assert!(!confirm_text.contains("[ Use software alone ]"));

        // Pressing Enter on default Cancel returns to hybrid chooser (does NOT create software key).
        assert_eq!(step.confirm(), IdentityStepAction::Nothing);
        assert!(
            rendered_text(&step).contains("› Split between the TPM and Windows credential store")
        );

        // Confirming hybrid directly prepares Hybrid.
        assert_eq!(
            step.confirm(),
            IdentityStepAction::Prepare(FirstUseTarget::Hybrid)
        );
    }

    #[test]
    fn software_only_defaults_to_explicit_acceptance_and_explains_file_backup_and_copy_risk() {
        let mut step = IdentityStep::default();
        step.begin_probing(
            RequestingOverlay::Connect,
            IdentityUse::Redeem,
            sample_checklist(),
        );
        step.finish_probe(FirstUseProbeResult::SoftwareOnly {
            software: SoftwareOption {
                tier: SoftwareFallbackTier::File,
                title: "In an owner-only file alone".to_owned(),
                risk: "Keys kept in an owner-only file alone are stored in plaintext on disk, may \
                       be extracted from a compromised machine, and travel with backups and \
                       copies."
                    .to_owned(),
            },
            unavailable_summary: Some("No TPM is available on this machine.".to_owned()),
            folded_summary: "Checked hardware: no hardware security chip available".to_owned(),
        });

        let text = rendered_text(&step);
        assert!(text.contains(SOFTWARE_QUESTION));
        assert!(text.contains("[ Use software alone ]"));
        assert!(text.contains("backups and copies"));
        assert!(text.contains("No TPM is available on this machine."));

        // Enter confirms explicit acceptance immediately when software is the only choice.
        assert_eq!(
            step.confirm(),
            IdentityStepAction::Prepare(FirstUseTarget::Software(SoftwareFallbackTier::File))
        );
    }

    #[test]
    fn blocked_probe_offers_remediation_and_r_retry_without_descending() {
        let mut step = IdentityStep::default();
        step.begin_probing(
            RequestingOverlay::Serve,
            IdentityUse::IssueInvite,
            sample_checklist(),
        );
        step.finish_probe(FirstUseProbeResult::Blocked {
            cause: "Could not access /dev/tpmrm0 (permission denied).".to_owned(),
            remediation: "Add this user to the tss group and retry.".to_owned(),
            folded_summary: "Checked hardware: TPM access denied".to_owned(),
        });
        let text = rendered_text(&step);
        assert!(text.contains("permission denied"));
        assert!(text.contains("tss group"));
        assert!(text.contains("r check again · Esc cancel"));
        assert!(!text.contains(SOFTWARE_QUESTION));

        assert_eq!(step.retry_probe(false), IdentityStepAction::RetryProbe);
        assert!(rendered_text(&step).contains("Checking what this machine can use"));
    }
}
