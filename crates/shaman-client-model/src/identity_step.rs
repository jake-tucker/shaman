//! Shared first-use decisions. The caller owns the form behind this step.
use shaman_protocol::SoftwareFallbackTier;
use std::time::Duration;

/// The use of the identity key a problem interrupted, tried again once it is
/// put right.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdentityUse {
    /// Standalone creation never activates serving or requests an invite.
    Create,
    EnableServing,
    PrepareInvite,
    InteractiveDesktop,
    InteractiveLaptop,
    LoginSelected(String, bool),
    LoginFromServe(String),
    LoginFromConnect(String),
    /// `/serve` preparing Serving.
    Serve,
    /// `/serve` issuing an Invite of the ways chosen.
    IssueInvite,
    /// `/pair` or `/connect` redeeming an Invite.
    Redeem,
    /// `/relay` logging in at the Relay at this address.
    RelayLogin(String),
}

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
    Settings,
}

impl RequestingOverlay {
    /// Overlay title shown on the border when drawing the step.
    pub const fn overlay_title(self) -> &'static str {
        match self {
            Self::Serve => " Serve ",
            Self::Pair | Self::Connect => " Connect ",
            Self::Settings => " Settings ",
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
    pub const fn glyph(self) -> &'static str {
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
    DevelopmentDefault,
    HardwareMlDsa87,
    HardwareMlDsa65,
    Hybrid,
    Software(SoftwareFallbackTier),
}

impl FirstUseTarget {
    pub const fn algorithm_label(self) -> &'static str {
        match self {
            Self::DevelopmentDefault | Self::HardwareMlDsa87 | Self::Software(_) => "ML-DSA-87",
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
    Completed(IdentityStepCompleted),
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
pub enum StepPhase {
    ReviewServing,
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
    id: uuid::Uuid,
    overlay: RequestingOverlay,
    resume: IdentityUse,
    serving: bool,
    release: bool,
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
            id: uuid::Uuid::new_v4(),
            overlay,
            resume,
            serving: false,
            release: true,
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
        if !matches!(active.phase, StepPhase::Probing { .. }) {
            return IdentityStepAction::Nothing;
        }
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
            StepPhase::ReviewServing
            | StepPhase::Probing { .. }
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
        if matches!(active.phase, StepPhase::ReviewServing) {
            active.serving = true;
            return self.retry_probe(default_probe_checklist());
        }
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
            StepPhase::ReviewServing
            | StepPhase::Probing { .. }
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
        if matches!(active.phase, StepPhase::ReviewServing) && !active.serving {
            return IdentityStepAction::Nothing;
        }
        match active.phase {
            StepPhase::PreparingHardware { .. } | StepPhase::PreparingChosen { .. } => {
                IdentityStepAction::Nothing
            }
            StepPhase::ReviewServing
            | StepPhase::Probing { .. }
            | StepPhase::ChooseHybrid { .. }
            | StepPhase::ConfirmSoftware { .. }
            | StepPhase::Blocked { .. } => {
                active.id = uuid::Uuid::new_v4();
                if !active.release {
                    let target = FirstUseTarget::DevelopmentDefault;
                    active.phase = StepPhase::PreparingChosen {
                        target,
                        notice_on_complete: "Identity created".into(),
                        folded_summary: "Development defaults".into(),
                    };
                    return IdentityStepAction::Prepare(target);
                }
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
                let overlay = active.overlay;
                self.active = None;
                IdentityStepAction::Cancelled {
                    overlay,
                    explanation: "Creation continues on this machine. The original action will not resume.",
                }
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
            StepPhase::ReviewServing
            | StepPhase::Probing { .. }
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
            StepPhase::ReviewServing | StepPhase::Probing { .. } => {
                "Checked this machine's key stores".to_owned()
            }
        };
        active.phase = StepPhase::Blocked {
            cause,
            remediation,
            folded_summary,
        };
    }

    pub fn start(
        &mut self,
        overlay: RequestingOverlay,
        resume: IdentityUse,
        serving: bool,
        release: bool,
    ) -> IdentityStepAction {
        self.begin_probing(overlay, resume, default_probe_checklist());
        self.active.as_mut().unwrap().release = release;
        if serving {
            self.active.as_mut().unwrap().phase = StepPhase::ReviewServing;
            IdentityStepAction::Nothing
        } else {
            self.retry_probe(default_probe_checklist())
        }
    }
    pub fn ask(&self, target: Option<FirstUseTarget>) -> Option<IdentityAsk> {
        let active = self.active.as_ref()?;
        Some(IdentityAsk {
            id: active.id,
            target,
            serving: active.serving,
        })
    }
    pub fn receive(&mut self, answer: IdentityAnswer) -> IdentityStepAction {
        if self.id() != Some(answer.id) {
            return IdentityStepAction::Nothing;
        }
        match answer.result {
            IdentityResult::Progress(elapsed) => {
                self.update_probe_progress(default_probe_checklist(), elapsed)
            }
            IdentityResult::Probed(result) => return self.finish_probe(result),
            IdentityResult::Failed { cause, remediation } => {
                self.preparation_failed(cause, remediation)
            }
            IdentityResult::Ready(notice) => return self.ready(notice),
        }
        IdentityStepAction::Nothing
    }
    pub fn ready(&mut self, notice: String) -> IdentityStepAction {
        let Some(active) = self.active.take() else {
            return IdentityStepAction::Nothing;
        };
        IdentityStepAction::Completed(IdentityStepCompleted {
            overlay: active.overlay,
            resume: active.resume,
            notice,
        })
    }
    pub fn phase(&self) -> Option<&StepPhase> {
        self.active.as_ref().map(|a| &a.phase)
    }
    pub fn id(&self) -> Option<uuid::Uuid> {
        self.active.as_ref().map(|a| a.id)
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

/// Maps a probed [`shaman_protocol::IdentityStatus`] (returned by
/// `GET /v1/server/identity?probe=true`) into the exact [`FirstUseProbeResult`]
/// driving the inline `"This machine's identity"` step.
pub fn probe_result_from_status(status: &shaman_protocol::IdentityStatus) -> FirstUseProbeResult {
    use shaman_protocol::PqCapabilityProbeStatus;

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
                folded_summary,
                ..
            } if status.software_consent.is_some_and(|consent| match tier {
                SoftwareFallbackTier::System => consent.system,
                SoftwareFallbackTier::File => consent.file,
                SoftwareFallbackTier::Unknown => false,
            }) =>
            {
                FirstUseProbeResult::HardwareReady {
                    target: FirstUseTarget::Software(*tier),
                    storage_label: storage_label.clone(),
                    folded_summary: folded_summary.clone(),
                }
            }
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

    let probe = status.hardware_probe.as_ref();
    FirstUseProbeResult::Blocked {
        cause: probe
            .and_then(|p| p.cause.clone())
            .unwrap_or_else(|| "Could not determine supported identity storage.".into()),
        remediation: probe
            .and_then(|p| p.remediation.clone())
            .unwrap_or_else(|| "Check access to hardware and key stores, then retry.".into()),
        folded_summary: "Storage check incomplete".into(),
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

pub const PURPOSE: &str = "Pairing, serving and relay logins use the same identity.";
pub const RESUME_WARNING: &str = "Serving is enabled. Creating an identity can resume serving immediately. Cancel and turn off serving in Remote access first to keep it off.";
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdentityAsk {
    pub id: uuid::Uuid,
    pub target: Option<FirstUseTarget>,
    pub serving: bool,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IdentityAnswer {
    pub id: uuid::Uuid,
    pub result: IdentityResult,
}
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IdentityResult {
    Progress(Duration),
    Probed(FirstUseProbeResult),
    Failed { cause: String, remediation: String },
    Ready(String),
}

pub fn saved_notice(record: &shaman_protocol::LocalIdentityRecordState) -> Option<String> {
    if let shaman_protocol::LocalIdentityRecordState::Present {
        storage, algorithm, ..
    } = record
    {
        Some(format!("{storage} ({algorithm})"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_precedes_probe_and_another_clients_success_retires_the_attempt() {
        let mut step = IdentityStep::default();
        assert_eq!(
            step.start(
                RequestingOverlay::Relay,
                IdentityUse::RelayLogin("relay".into()),
                true,
                true
            ),
            IdentityStepAction::Nothing
        );
        assert!(matches!(step.phase(), Some(StepPhase::ReviewServing)));
        assert_eq!(step.retry_probe(vec![]), IdentityStepAction::Nothing);
        assert_eq!(step.confirm(), IdentityStepAction::RetryProbe);
        let id = step.id().unwrap();
        let winner = step.ready("In the secure store".into());
        assert!(
            matches!(winner,IdentityStepAction::Completed(done) if done.resume==IdentityUse::RelayLogin("relay".into()))
        );
        assert_eq!(
            step.receive(IdentityAnswer {
                id,
                result: IdentityResult::Ready("late".into())
            }),
            IdentityStepAction::Nothing
        );
        assert!(!step.is_open());
    }
    #[test]
    fn retry_and_close_ignore_previous_answers() {
        let mut step = IdentityStep::default();
        step.start(
            RequestingOverlay::Pair,
            IdentityUse::PrepareInvite,
            false,
            true,
        );
        let id = step.id().unwrap();
        step.receive(IdentityAnswer {
            id,
            result: IdentityResult::Failed {
                cause: "Permission denied".into(),
                remediation: "Unlock the key store".into(),
            },
        });
        assert!(matches!(step.phase(), Some(StepPhase::Blocked { .. })));
        assert_eq!(
            step.retry_probe(default_probe_checklist()),
            IdentityStepAction::RetryProbe
        );
        assert_eq!(
            step.receive(IdentityAnswer {
                id,
                result: IdentityResult::Ready("stale".into())
            }),
            IdentityStepAction::Nothing
        );
        assert!(matches!(step.phase(), Some(StepPhase::Probing { .. })));
        step.cancel();
        assert_eq!(
            step.start(
                RequestingOverlay::Settings,
                IdentityUse::Create,
                false,
                false
            ),
            IdentityStepAction::Prepare(FirstUseTarget::DevelopmentDefault)
        );
        let id = step.id().unwrap();
        step.cancel();
        assert_eq!(
            step.receive(IdentityAnswer {
                id,
                result: IdentityResult::Ready("created".into())
            }),
            IdentityStepAction::Nothing
        );
        assert!(!step.is_open());
    }
}
