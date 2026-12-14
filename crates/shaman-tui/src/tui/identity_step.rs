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

use std::time::Duration;

use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

use super::{
    identity_modal::IdentityUse,
    render::{key_lines, wrapped_lines},
};
use crate::{protocol::SoftwareFallbackTier, theme::Theme};

/// Heading drawn inside the requesting overlay when a choice or probe is active.
pub const HEADING: &str = "This machine's identity";

/// Guarded question asked before keeping an identity in software alone.
pub const SOFTWARE_QUESTION: &str = "Use software alone?";

/// Elapsed threshold at which probing acknowledges the wait (Spec #1130).
pub const SLOW_WAIT_AT: Duration = Duration::from_secs(2);

/// Elapsed threshold at which probing explains nothing changed and Esc cancels.
pub const LONG_WAIT_AT: Duration = Duration::from_secs(8);

/// Wait acknowledgment at 2 seconds.
pub const SLOW_WAIT_NOTICE: &str = "Still checking this machine's hardware and key stores…";

/// Extended wait notice at 8 seconds.
pub const LONG_WAIT_NOTICE: &str = "This is taking longer than expected. Nothing has been created \
                                    or changed; press Esc to cancel.";

/// In-place explanation shown in the requesting overlay when the user cancels
/// the first-use identity step before any key is created.
pub const CANCELLED_IN_PLACE: &str = "Cancelled before creating this machine's identity. Nothing \
                                      was changed, and your input has been kept.";

/// Requesting overlay that owns the box drawing the first-use step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestingOverlay {
    Serve,
    Pair,
    Connect,
    Relay,
}

impl RequestingOverlay {
    /// Overlay title shown on the border when drawing the step.
    pub const fn overlay_title(self) -> &'static str {
        match self {
            Self::Serve => " Serve ",
            Self::Pair | Self::Connect => " Connect ",
            Self::Relay => " Relays ",
        }
    }
}

/// Status of one probe checklist row while probing is running.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeRowStatus {
    Pending,
    Checking,
    Supported,
    Unsupported,
    Blocked,
    TimedOut,
}

impl ProbeRowStatus {
    const fn glyph(self) -> &'static str {
        match self {
            Self::Pending => "·",
            Self::Checking => "…",
            Self::Supported => "✓",
            Self::Unsupported => "–",
            Self::Blocked | Self::TimedOut => "!",
        }
    }
}

/// One row of the live probe checklist.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProbeRow {
    pub label: String,
    pub status: ProbeRowStatus,
    pub detail: Option<String>,
}

/// Hardware or hybrid/software strategy chosen in the first-use step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirstUseTarget {
    HardwareMlDsa87,
    HardwareMlDsa65,
    Hybrid,
    Software(SoftwareFallbackTier),
}

impl FirstUseTarget {
    pub const fn algorithm_label(self) -> &'static str {
        match self {
            Self::HardwareMlDsa87 | Self::Software(_) => "ML-DSA-87",
            Self::HardwareMlDsa65 => "ML-DSA-65",
            Self::Hybrid => "P-256 with ML-DSA-65",
        }
    }
}

/// Details for an available hybrid option in the chooser.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HybridOption {
    /// Actual store title, e.g. `"Split between the TPM and Windows credential store"`.
    pub title: String,
    /// Hardware name used in the quiet explanation, e.g. `"the TPM"` or `"the Secure Enclave"`.
    pub hardware_name: String,
}

/// Details for a software-alone option (either beside hybrid or as the sole choice).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SoftwareOption {
    pub tier: SoftwareFallbackTier,
    /// Actual store title, e.g. `"In the login keychain alone"` or `"In an owner-only file alone"`.
    pub title: String,
    /// Actual storage risk explanation (extraction risk, and backups/copies for plaintext files).
    pub risk: String,
}

/// Complete probe outcome driving the first-use step once probing completes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FirstUseProbeResult {
    /// Hardware ML-DSA (87 or 65) is available: NO chooser is drawn; show
    /// preparation only and then `"Identity kept in <store> (<alg>)"`.
    HardwareReady {
        target: FirstUseTarget,
        /// Actual store phrase, e.g. `"the Secure Enclave"`.
        storage_label: String,
        folded_summary: String,
    },
    /// Hybrid is the strongest available choice; hybrid is preselected without
    /// warning, and software alone sits beside it behind a Cancel-default confirmation.
    HybridStrongest {
        hybrid: HybridOption,
        software: Option<SoftwareOption>,
        unavailable_summary: Option<String>,
        folded_summary: String,
    },
    /// Only software alone is available; opens on the guarded `"Use software alone?"`
    /// question defaulting to explicit acceptance (`Use software alone`).
    SoftwareOnly {
        software: SoftwareOption,
        unavailable_summary: Option<String>,
        folded_summary: String,
    },
    /// Probe was blocked by lock, permissions, timeout, or ambiguous support:
    /// offer remediation and `r` to check again without descending silently.
    Blocked {
        cause: String,
        remediation: String,
        folded_summary: String,
    },
}

/// Action returned by key handling inside [`IdentityStep`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdentityStepAction {
    Nothing,
    /// Re-run the capability probe (`r`).
    RetryProbe,
    /// Prepare and install `target` (after any required confirmation).
    Prepare(FirstUseTarget),
    /// User cancelled with Esc: nothing changed, show `explanation` in place in `overlay`.
    Cancelled {
        overlay: RequestingOverlay,
        explanation: &'static str,
    },
}

/// Result delivered to the overlay once preparation finishes cleanly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdentityStepCompleted {
    pub overlay: RequestingOverlay,
    pub resume: IdentityUse,
    /// Completion line naming actual store and algorithm, e.g.
    /// `"Identity kept in the Secure Enclave (ML-DSA-87)"`.
    pub notice: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum StepPhase {
    Probing {
        checklist: Vec<ProbeRow>,
        elapsed: Duration,
    },
    /// Hardware ML-DSA preparation only — no chooser is ever drawn.
    PreparingHardware {
        target: FirstUseTarget,
        storage_label: String,
        folded_summary: String,
    },
    /// Hybrid preselected (index 0, no warning) with software alone at index 1.
    ChooseHybrid {
        hybrid: HybridOption,
        software: Option<SoftwareOption>,
        unavailable_summary: Option<String>,
        folded_summary: String,
        /// 0 = hybrid, 1 = software alone (only when `software.is_some()`).
        selected: usize,
        error: Option<String>,
    },
    /// Guarded `"Use software alone?"` confirmation.
    ///
    /// - When `return_to_hybrid` is `Some(_)`: defaults to Cancel (`on_accept = false`).
    /// - When `return_to_hybrid` is `None`: software is the sole choice, defaults
    ///   to explicit acceptance (`on_accept = true`).
    ConfirmSoftware {
        software: SoftwareOption,
        unavailable_summary: Option<String>,
        folded_summary: String,
        on_accept: bool,
        return_to_hybrid: Option<HybridOption>,
        error: Option<String>,
    },
    /// Blocked by lock, permissions, timeout, or ambiguous support.
    Blocked {
        cause: String,
        remediation: String,
        folded_summary: String,
    },
    /// Preparing the user-confirmed hybrid or software identity.
    PreparingChosen {
        target: FirstUseTarget,
        notice_on_complete: String,
        folded_summary: String,
    },
}

/// Active first-use identity step embedded inside a requesting overlay.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct IdentityStep {
    active: Option<ActiveStep>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ActiveStep {
    overlay: RequestingOverlay,
    resume: IdentityUse,
    phase: StepPhase,
}

impl IdentityStep {
    /// Begins probing for `overlay` while holding `resume`.
    pub fn begin_probing(
        &mut self,
        overlay: RequestingOverlay,
        resume: IdentityUse,
        checklist: Vec<ProbeRow>,
    ) {
        self.active = Some(ActiveStep {
            overlay,
            resume,
            phase: StepPhase::Probing {
                checklist,
                elapsed: Duration::ZERO,
            },
        });
    }

    /// Returns whether a first-use step is active at all.
    pub fn is_open(&self) -> bool {
        self.active.is_some()
    }

    /// Returns whether a first-use step is currently standing in `overlay`.
    pub fn is_open_for(&self, overlay: RequestingOverlay) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.overlay == overlay)
    }

    /// Which overlay owns the currently open step, if any.
    pub fn overlay(&self) -> Option<RequestingOverlay> {
        self.active.as_ref().map(|active| active.overlay)
    }

    /// Updates live probe progress and elapsed wait duration (for 2s/8s notices).
    pub fn update_probe_progress(&mut self, checklist: Vec<ProbeRow>, elapsed: Duration) {
        if let Some(ActiveStep {
            phase:
                StepPhase::Probing {
                    checklist: current,
                    elapsed: current_elapsed,
                },
            ..
        }) = self.active.as_mut()
        {
            *current = checklist;
            *current_elapsed = elapsed;
        }
    }

    /// Applies the completed probe outcome, folding the checklist into a single
    /// quiet line. If hardware ML-DSA is available, immediately requests
    /// preparation without drawing a chooser.
    pub fn finish_probe(&mut self, result: FirstUseProbeResult) -> IdentityStepAction {
        let Some(active) = self.active.as_mut() else {
            return IdentityStepAction::Nothing;
        };
        match result {
            FirstUseProbeResult::HardwareReady {
                target,
                storage_label,
                folded_summary,
            } => {
                active.phase = StepPhase::PreparingHardware {
                    target,
                    storage_label,
                    folded_summary,
                };
                IdentityStepAction::Prepare(target)
            }
            FirstUseProbeResult::HybridStrongest {
                hybrid,
                software,
                unavailable_summary,
                folded_summary,
            } => {
                active.phase = StepPhase::ChooseHybrid {
                    hybrid,
                    software,
                    unavailable_summary,
                    folded_summary,
                    selected: 0, // Hybrid preselected with no warning.
                    error: None,
                };
                IdentityStepAction::Nothing
            }
            FirstUseProbeResult::SoftwareOnly {
                software,
                unavailable_summary,
                folded_summary,
            } => {
                active.phase = StepPhase::ConfirmSoftware {
                    software,
                    unavailable_summary,
                    folded_summary,
                    on_accept: true, // Default to explicit acceptance when software is the only choice.
                    return_to_hybrid: None,
                    error: None,
                };
                IdentityStepAction::Nothing
            }
            FirstUseProbeResult::Blocked {
                cause,
                remediation,
                folded_summary,
            } => {
                active.phase = StepPhase::Blocked {
                    cause,
                    remediation,
                    folded_summary,
                };
                IdentityStepAction::Nothing
            }
        }
    }

    /// Moves selection up/down (`↑`/`↓`) or switches confirmation buttons (`←`/`→`/`Tab`).
    pub fn step_selection(&mut self, delta: isize) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        match &mut active.phase {
            StepPhase::ChooseHybrid {
                software, selected, ..
            } => {
                let count = if software.is_some() { 2isize } else { 1isize };
                *selected = (*selected as isize + delta).rem_euclid(count) as usize;
            }
            StepPhase::ConfirmSoftware { on_accept, .. } => {
                *on_accept = !*on_accept;
            }
            StepPhase::Probing { .. }
            | StepPhase::PreparingHardware { .. }
            | StepPhase::Blocked { .. }
            | StepPhase::PreparingChosen { .. } => {}
        }
    }

    /// Handles `Enter` on the current step phase.
    pub fn confirm(&mut self) -> IdentityStepAction {
        let Some(active) = self.active.as_mut() else {
            return IdentityStepAction::Nothing;
        };
        match active.phase.clone() {
            StepPhase::ChooseHybrid {
                hybrid,
                software,
                unavailable_summary,
                folded_summary,
                selected,
                ..
            } => {
                if selected == 0 || software.is_none() {
                    let notice = format!(
                        "Identity {} (P-256 with ML-DSA-65)",
                        lower_lead(&hybrid.title)
                    );
                    active.phase = StepPhase::PreparingChosen {
                        target: FirstUseTarget::Hybrid,
                        notice_on_complete: notice,
                        folded_summary,
                    };
                    IdentityStepAction::Prepare(FirstUseTarget::Hybrid)
                } else if let Some(software) = software {
                    // Beside hybrid, guarded software confirmation opens on Cancel.
                    active.phase = StepPhase::ConfirmSoftware {
                        software,
                        unavailable_summary,
                        folded_summary,
                        on_accept: false,
                        return_to_hybrid: Some(hybrid),
                        error: None,
                    };
                    IdentityStepAction::Nothing
                } else {
                    IdentityStepAction::Nothing
                }
            }
            StepPhase::ConfirmSoftware {
                software,
                unavailable_summary,
                folded_summary,
                on_accept,
                return_to_hybrid,
                ..
            } => {
                if !on_accept {
                    if let Some(hybrid) = return_to_hybrid {
                        active.phase = StepPhase::ChooseHybrid {
                            hybrid,
                            software: Some(software),
                            unavailable_summary,
                            folded_summary,
                            selected: 0,
                            error: None,
                        };
                        return IdentityStepAction::Nothing;
                    }
                    let overlay = active.overlay;
                    self.active = None;
                    return IdentityStepAction::Cancelled {
                        overlay,
                        explanation: CANCELLED_IN_PLACE,
                    };
                }
                let target = FirstUseTarget::Software(software.tier);
                let notice = format!(
                    "Identity {} ({})",
                    lower_lead(&software.title),
                    target.algorithm_label()
                );
                active.phase = StepPhase::PreparingChosen {
                    target,
                    notice_on_complete: notice,
                    folded_summary,
                };
                IdentityStepAction::Prepare(target)
            }
            StepPhase::Probing { .. }
            | StepPhase::PreparingHardware { .. }
            | StepPhase::Blocked { .. }
            | StepPhase::PreparingChosen { .. } => IdentityStepAction::Nothing,
        }
    }

    /// Handles `r` (check again) when the step is not currently preparing a key.
    pub fn retry_probe(&mut self, checklist: Vec<ProbeRow>) -> IdentityStepAction {
        let Some(active) = self.active.as_mut() else {
            return IdentityStepAction::Nothing;
        };
        match active.phase {
            StepPhase::PreparingHardware { .. } | StepPhase::PreparingChosen { .. } => {
                IdentityStepAction::Nothing
            }
            StepPhase::Probing { .. }
            | StepPhase::ChooseHybrid { .. }
            | StepPhase::ConfirmSoftware { .. }
            | StepPhase::Blocked { .. } => {
                active.phase = StepPhase::Probing {
                    checklist,
                    elapsed: Duration::ZERO,
                };
                IdentityStepAction::RetryProbe
            }
        }
    }

    /// Handles `Esc`: backs out of guarded software confirmation to the hybrid
    /// chooser when hybrid is available, or cancels the step cleanly in place
    /// (changing nothing and preserving overlay input).
    pub fn cancel(&mut self) -> IdentityStepAction {
        let Some(active) = self.active.as_mut() else {
            return IdentityStepAction::Nothing;
        };
        match active.phase.clone() {
            StepPhase::PreparingHardware { .. } | StepPhase::PreparingChosen { .. } => {
                IdentityStepAction::Nothing
            }
            StepPhase::ConfirmSoftware {
                software,
                unavailable_summary,
                folded_summary,
                return_to_hybrid: Some(hybrid),
                ..
            } => {
                active.phase = StepPhase::ChooseHybrid {
                    hybrid,
                    software: Some(software),
                    unavailable_summary,
                    folded_summary,
                    selected: 0,
                    error: None,
                };
                IdentityStepAction::Nothing
            }
            StepPhase::Probing { .. }
            | StepPhase::ChooseHybrid { .. }
            | StepPhase::ConfirmSoftware {
                return_to_hybrid: None,
                ..
            }
            | StepPhase::Blocked { .. } => {
                let overlay = active.overlay;
                self.active = None;
                IdentityStepAction::Cancelled {
                    overlay,
                    explanation: CANCELLED_IN_PLACE,
                }
            }
        }
    }

    /// Completes key preparation, closes the step, and returns the completion
    /// notice + held action to resume automatically.
    pub fn preparation_succeeded(
        &mut self,
        override_notice: Option<String>,
    ) -> Option<IdentityStepCompleted> {
        let active = self.active.take()?;
        let notice = match active.phase {
            StepPhase::PreparingHardware {
                target,
                storage_label,
                ..
            } => override_notice.unwrap_or_else(|| {
                format!(
                    "Identity kept in {storage_label} ({})",
                    target.algorithm_label()
                )
            }),
            StepPhase::PreparingChosen {
                notice_on_complete, ..
            } => override_notice.unwrap_or(notice_on_complete),
            other => {
                self.active = Some(ActiveStep {
                    phase: other,
                    ..active
                });
                return None;
            }
        };
        Some(IdentityStepCompleted {
            overlay: active.overlay,
            resume: active.resume,
            notice,
        })
    }

    /// Reports a preparation failure, leaving the step open on a retryable
    /// blocked screen with nothing created or changed.
    pub fn preparation_failed(&mut self, cause: String, remediation: String) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        let folded_summary = match &active.phase {
            StepPhase::PreparingHardware { folded_summary, .. }
            | StepPhase::PreparingChosen { folded_summary, .. }
            | StepPhase::ChooseHybrid { folded_summary, .. }
            | StepPhase::ConfirmSoftware { folded_summary, .. }
            | StepPhase::Blocked { folded_summary, .. } => folded_summary.clone(),
            StepPhase::Probing { .. } => "Checked this machine's key stores".to_owned(),
        };
        active.phase = StepPhase::Blocked {
            cause,
            remediation,
            folded_summary,
        };
    }

    /// Renders the step's lines to be drawn directly inside the requesting
    /// overlay's own box (never a separate modal).
    pub(crate) fn render_lines(&self, width: u16, theme: &Theme) -> Option<Vec<Line<'static>>> {
        let active = self.active.as_ref()?;
        let bold = |style: Style| style.add_modifier(Modifier::BOLD);
        let mut lines = Vec::new();
        match &active.phase {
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
        Some(lines)
    }
}

fn lower_lead(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Initial live probe checklist shown while checking this machine's hardware
/// and key stores during first-use identity discovery.
pub fn default_probe_checklist() -> Vec<ProbeRow> {
    vec![
        ProbeRow {
            label: "Hardware ML-DSA-87".to_owned(),
            status: ProbeRowStatus::Checking,
            detail: None,
        },
        ProbeRow {
            label: "Hardware ML-DSA-65".to_owned(),
            status: ProbeRowStatus::Pending,
            detail: None,
        },
        ProbeRow {
            label: "Hybrid (P-256 with ML-DSA-65)".to_owned(),
            status: ProbeRowStatus::Pending,
            detail: None,
        },
        ProbeRow {
            label: "Platform credential store".to_owned(),
            status: ProbeRowStatus::Pending,
            detail: None,
        },
    ]
}

/// Maps a probed [`crate::protocol::IdentityStatus`] (returned by
/// `GET /v1/server/identity?probe=true`) into the exact [`FirstUseProbeResult`]
/// driving the inline `"This machine's identity"` step.
pub fn probe_result_from_status(status: &crate::protocol::IdentityStatus) -> FirstUseProbeResult {
    use crate::protocol::{HardwareProbeOutcome, PqCapabilityProbeStatus};

    if let Some(pq) = &status.pq_probe {
        return match pq {
            PqCapabilityProbeStatus::HardwareMlDsa87 {
                storage_label,
                folded_summary,
            } => FirstUseProbeResult::HardwareReady {
                target: FirstUseTarget::HardwareMlDsa87,
                storage_label: storage_label.clone(),
                folded_summary: folded_summary.clone(),
            },
            PqCapabilityProbeStatus::HardwareMlDsa65 {
                storage_label,
                folded_summary,
            } => FirstUseProbeResult::HardwareReady {
                target: FirstUseTarget::HardwareMlDsa65,
                storage_label: storage_label.clone(),
                folded_summary: folded_summary.clone(),
            },
            PqCapabilityProbeStatus::HybridChoice {
                hybrid_storage_label,
                hardware_name,
                software_tier,
                software_storage_label,
                unavailable_summary,
                folded_summary,
            } => FirstUseProbeResult::HybridStrongest {
                hybrid: HybridOption {
                    title: format!("Split between {hybrid_storage_label}"),
                    hardware_name: hardware_name.clone(),
                },
                software: software_tier.map(|tier| {
                    software_option_with_label(tier, software_storage_label.as_deref())
                }),
                unavailable_summary: unavailable_summary.clone(),
                folded_summary: folded_summary.clone(),
            },
            PqCapabilityProbeStatus::SoftwareOnly {
                tier,
                storage_label,
                unavailable_summary,
                folded_summary,
            } => FirstUseProbeResult::SoftwareOnly {
                software: software_option_with_label(*tier, Some(storage_label.as_str())),
                unavailable_summary: unavailable_summary.clone(),
                folded_summary: folded_summary.clone(),
            },
            PqCapabilityProbeStatus::Blocked {
                cause,
                remediation,
                folded_summary,
            } => FirstUseProbeResult::Blocked {
                cause: cause.clone(),
                remediation: remediation.clone(),
                folded_summary: folded_summary.clone(),
            },
        };
    }

    let Some(probe) = &status.hardware_probe else {
        let tier = status
            .strongest_software_tier
            .unwrap_or(SoftwareFallbackTier::File);
        return FirstUseProbeResult::SoftwareOnly {
            software: software_option_with_label(tier, None),
            unavailable_summary: None,
            folded_summary: "Checked software identity storage".to_owned(),
        };
    };

    match probe.outcome {
        HardwareProbeOutcome::Available => FirstUseProbeResult::HardwareReady {
            target: FirstUseTarget::HardwareMlDsa87,
            storage_label: format!("the {}", probe.backend),
            folded_summary: format!("Checked {}", probe.backend),
        },
        HardwareProbeOutcome::Unavailable => {
            let tier = status
                .strongest_software_tier
                .unwrap_or(SoftwareFallbackTier::File);
            FirstUseProbeResult::SoftwareOnly {
                software: software_option_with_label(tier, None),
                unavailable_summary: probe.cause.clone(),
                folded_summary: format!("{} unavailable; software fallback ready", probe.backend),
            }
        }
        HardwareProbeOutcome::FixableBlock | HardwareProbeOutcome::Transient => {
            FirstUseProbeResult::Blocked {
                cause: probe
                    .cause
                    .clone()
                    .unwrap_or_else(|| format!("{} is not ready yet", probe.backend)),
                remediation: probe
                    .remediation
                    .clone()
                    .unwrap_or_else(|| "Resolve the block and press r to check again.".to_owned()),
                folded_summary: format!("{} blocked", probe.backend),
            }
        }
    }
}

fn software_option_with_label(
    tier: SoftwareFallbackTier,
    storage_label: Option<&str>,
) -> SoftwareOption {
    match tier {
        SoftwareFallbackTier::System => {
            let label = storage_label.unwrap_or("the platform credential store");
            SoftwareOption {
                tier,
                title: format!("In {label} alone"),
                risk: format!(
                    "Keys kept in {label} alone are kept out of backups, but can be read into \
                     memory and extracted from a compromised machine by another process running \
                     as this user."
                ),
            }
        }
        SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => {
            let label = storage_label.unwrap_or("an owner-only file");
            SoftwareOption {
                tier,
                title: format!("In {label} alone"),
                risk: format!(
                    "Keys kept in {label} alone sit in plaintext on disk, may be extracted from a \
                     compromised machine, and travel with backups, synced directories, and copies."
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Theme;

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

        assert_eq!(
            step.retry_probe(sample_checklist()),
            IdentityStepAction::RetryProbe
        );
        assert!(rendered_text(&step).contains("Checking what this machine can use"));
    }
}
