//! The one guarded modal the TUI opens over this machine's own Server's
//! identity key (ADR-0096).
//!
//! Wherever a use of the key — `/serve` preparing Serving or issuing an
//! Invite, `/pair` or `/connect` fetching an Invite by its short code or
//! redeeming one, `/relay` logging in — is refused for want of it, the
//! Server says why in kind ([`IdentityKeyProblem`]), and this modal says
//! what failed and what its reader can do, offering only what that kind
//! allows:
//!
//! - No hardware can keep a new key, and this machine may keep it in
//!   software instead: the risk of the strongest software that would, and
//!   allowing it (`Use platform credential store`, `Use owner-only file`).
//! - Something its reader can put right stands in the way — a locked login
//!   keychain, a TPM locked out: `Retry`, and nothing more. No plaintext file
//!   is offered over a locked keychain, and no new identity over a key that
//!   may yet be got: the command line keeps both, deliberately.
//! - The key is gone for good: what a new identity would end, and starting
//!   again with one (`Replace identity`).
//!
//! Allowing software, or starting again, tries the use it interrupted again
//! at once, so the reader lands where they were going. `/serve`'s move of a
//! software-backed key to hardware is asked here too, saying what it ends.
//!
//! Each act that changes the Server's identity is guarded: the keys open on
//! `Cancel`, and the act is taken only with them moved onto it and Enter
//! pressed, or its button pressed. Esc cancels, changing nothing. Once an
//! act is asked of the Server the modal stands until it answers: neither
//! Esc nor another refusal puts it away, so what the act did, and the use
//! it tries again, are never lost.

use std::cell::RefCell;

use ratatui::layout::{Position, Rect};

use shaman_client_model::{
    identity_copy::{
        FILE_RISK, LINGERING_AUTHORITY_WARNING, REPLACEMENT_COST_EXPLANATION, SYSTEM_RISK,
    },
    provider_management::refusal_sentence,
};

use crate::protocol::{
    IdentityBlastRadius, IdentityKeyProblem, IdentityProblemDisposition, SoftwareFallbackTier,
};

/// What moving to hardware does, said before it is.
const MOVES: &str = "A new identity key is made in this machine's hardware, where it cannot be \
                     copied, and this one is let go of.";

/// What a new identity leaves standing, beside what it ends.
const KEPT: &str = "relay addresses and serve-through settings are kept";

/// What moving to hardware leaves running.
const UNINTERRUPTED: &str = "Sessions and turns running on this machine carry on.";

/// What the button that puts the modal away says.
pub(super) const CANCEL: &str = "Cancel";

pub use shaman_client_model::identity_step::IdentityUse;

/// What the Client's own Server is asked to do of its identity, confirmed
/// in the modal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityAct {
    /// Let a new key be kept in this software, on this machine alone.
    AllowSoftware(SoftwareFallbackTier),
    /// Replace identity, ending every Pairing and Relay Login.
    Replace,
    /// Replace the software-backed key with one in hardware, ending every
    /// Pairing and Relay Login.
    MoveToHardware,
}

impl IdentityAct {
    /// What the button it is taken by says.
    fn label(self) -> &'static str {
        match self {
            Self::AllowSoftware(SoftwareFallbackTier::System) => "Use platform credential store",
            Self::AllowSoftware(_) => "Use owner-only file",
            Self::Replace => "Replace identity",
            Self::MoveToHardware => "Move to hardware",
        }
    }
}

/// One act the modal asked the Server for, told apart from every other so
/// its answer reaches only the modal that asked.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct IdentityRequest(u64);

/// What the modal asks its reader to choose, beside `Cancel`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ask {
    /// Try again: no change to the identity, so the keys open on it.
    Retry,
    /// Have the Server take this act: guarded, so the keys open on `Cancel`.
    Act(IdentityAct),
}

impl Ask {
    fn label(self) -> &'static str {
        match self {
            Self::Retry => "Retry",
            Self::Act(act) => act.label(),
        }
    }
}

/// What came of pressing a button of the modal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum IdentityChoice {
    /// Nothing to do: the modal closed, or waits on an act already asked.
    Nothing,
    /// Try the interrupted use again; the modal has closed.
    Retry(IdentityUse),
    /// Ask the Server for `act`, answering under `request`.
    Act {
        request: IdentityRequest,
        act: IdentityAct,
    },
}

/// What the Server's answer to an act left to do, once the modal closed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct IdentityActed {
    pub(super) act: IdentityAct,
    /// The use to try again, where the act put right what stopped it.
    pub(super) retry: Option<IdentityUse>,
}

/// Which of the modal's buttons a press landed on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum IdentityPress {
    Act,
    Cancel,
}

/// Where a frame drew the modal's buttons.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct IdentityButtons {
    pub(super) act: Rect,
    pub(super) cancel: Rect,
}

/// The modal, while it stands.
#[derive(Clone, Debug, Default)]
pub(super) struct IdentityModal {
    pub(super) current: Option<String>,
    open: Option<Open>,
    last_request: u64,
    buttons: RefCell<Option<IdentityButtons>>,
}

#[derive(Clone, Debug)]
struct Open {
    ask: Ask,
    /// What failed, where something did.
    problem: Option<IdentityKeyProblem>,
    /// What a new identity would end.
    blast_radius: IdentityBlastRadius,
    /// Optional human-readable target label for a voluntary strongest upgrade.
    upgrade_target: Option<String>,
    /// The use to try again once its problem is put right.
    retry: Option<IdentityUse>,
    /// Whether the keys are on the act's button rather than on `Cancel`.
    on_act: bool,
    /// The act asked of the Server and awaited.
    acting: Option<IdentityRequest>,
    /// Why the last act asked failed.
    error: Option<String>,
}

/// The modal as a frame draws it.
#[derive(Clone, Debug)]
pub(super) struct IdentityModalView<'a> {
    pub(super) heading: &'static str,
    /// What is said, paragraph by paragraph, and whether each is a warning.
    pub(super) said: Vec<(String, bool)>,
    pub(super) act: &'static str,
    pub(super) on_act: bool,
    pub(super) acting: bool,
    pub(super) error: Option<&'a str>,
}

impl IdentityModal {
    /// Opens the modal over `problem`, which stopped `retry`, in place of
    /// whatever modal stood before — unless that one awaits an act it asked
    /// of the Server, which stands until answered. What a new identity
    /// would end is the problem's own count where it says one, else
    /// `blast_radius`.
    pub(super) fn open_problem(
        &mut self,
        problem: IdentityKeyProblem,
        blast_radius: IdentityBlastRadius,
        retry: IdentityUse,
    ) {
        if self.is_acting() {
            return;
        }
        let ask = match problem.disposition {
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier:
                    tier @ (SoftwareFallbackTier::System | SoftwareFallbackTier::File),
            } => Ask::Act(IdentityAct::AllowSoftware(tier)),
            IdentityProblemDisposition::ConfirmedPermanentLoss => Ask::Act(IdentityAct::Replace),
            // A tier or kind this build does not know offers nothing it
            // cannot say the risk of: the reader puts it right and tries again.
            IdentityProblemDisposition::FallbackEligible { .. }
            | IdentityProblemDisposition::FixableUnlock
            | IdentityProblemDisposition::RemediationOnly
            | IdentityProblemDisposition::Unknown => Ask::Retry,
        };
        self.open = Some(Open {
            ask,
            blast_radius: problem.blast_radius.unwrap_or(blast_radius),
            upgrade_target: None,
            problem: Some(problem),
            retry: Some(retry),
            on_act: ask == Ask::Retry,
            acting: None,
            error: None,
        });
    }

    /// Opens the modal asking whether to move the software-backed key to
    /// hardware, ending what `blast_radius` counts — unless one stands
    /// awaiting an act already.
    pub(super) fn open_move_to_hardware(&mut self, blast_radius: IdentityBlastRadius) {
        if self.is_acting() {
            return;
        }
        self.open = Some(Open {
            ask: Ask::Act(IdentityAct::MoveToHardware),
            problem: None,
            blast_radius,
            upgrade_target: None,
            retry: None,
            on_act: false,
            acting: None,
            error: None,
        });
    }

    /// Opens the guarded confirmation for a voluntary strongest identity upgrade
    /// (defaulting to Cancel, explaining re-pairing/relay-login costs and
    /// lingering authority; a failed replacement leaves everything intact).
    pub(super) fn open_voluntary_upgrade(
        &mut self,
        target_label: String,
        blast_radius: IdentityBlastRadius,
    ) {
        if self.is_acting() {
            return;
        }
        self.open = Some(Open {
            ask: Ask::Act(IdentityAct::MoveToHardware),
            problem: None,
            blast_radius,
            upgrade_target: Some(target_label),
            retry: None,
            on_act: false,
            acting: None,
            error: None,
        });
    }

    pub(super) fn recover(&mut self, target: String, radius: IdentityBlastRadius) {
        if self.is_acting() {
            return;
        }
        self.open_voluntary_upgrade(target, radius);
        if let Some(open) = &mut self.open {
            open.ask = Ask::Act(IdentityAct::Replace);
        }
    }
    pub(super) fn invalidate(&mut self) {
        self.open = None;
        self.current = None;
    }
    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Whether the modal awaits the Server's answer to an act it asked.
    fn is_acting(&self) -> bool {
        self.open.as_ref().is_some_and(|open| open.acting.is_some())
    }

    /// Puts the modal away, changing nothing — unless it awaits the answer
    /// to an act, which it stands for.
    pub(super) fn cancel(&mut self) {
        if !self.is_acting() {
            self.open = None;
        }
    }

    /// Moves the keys between the act's button and `Cancel`.
    pub(super) fn switch(&mut self) {
        if let Some(open) = self.open.as_mut()
            && open.acting.is_none()
        {
            open.on_act = !open.on_act;
        }
    }

    /// Presses the button the keys are on.
    pub(super) fn choose(&mut self) -> IdentityChoice {
        let Some(open) = self.open.as_mut() else {
            return IdentityChoice::Nothing;
        };
        if open.acting.is_some() {
            return IdentityChoice::Nothing;
        }
        if !open.on_act {
            self.open = None;
            return IdentityChoice::Nothing;
        }
        let act = match open.ask {
            Ask::Retry => {
                let retry = open.retry.clone();
                self.open = None;
                return retry.map_or(IdentityChoice::Nothing, IdentityChoice::Retry);
            }
            Ask::Act(act) => act,
        };
        self.last_request += 1;
        let request = IdentityRequest(self.last_request);
        open.acting = Some(request);
        open.error = None;
        IdentityChoice::Act { request, act }
    }

    /// Presses the button `press` names, as the keys would: the keys move
    /// onto it, unless an act is awaited.
    pub(super) fn press(&mut self, press: IdentityPress) -> IdentityChoice {
        match self.open.as_mut() {
            Some(open) if open.acting.is_none() => {
                open.on_act = press == IdentityPress::Act;
                self.choose()
            }
            _ => IdentityChoice::Nothing,
        }
    }

    /// Takes what the Server answered the act asked under `request`: done,
    /// the modal closes, answering what was done and the use to try again;
    /// refused, it says why and stays. An answer to an act this modal does
    /// not await moves nothing.
    pub(super) fn acted(
        &mut self,
        request: IdentityRequest,
        result: Result<(), String>,
    ) -> Option<IdentityActed> {
        let open = self.open.as_mut()?;
        if open.acting != Some(request) {
            return None;
        }
        open.acting = None;
        match result {
            Ok(()) => {
                let open = self.open.take()?;
                let Ask::Act(act) = open.ask else {
                    return None;
                };
                Some(IdentityActed {
                    act,
                    retry: if act == IdentityAct::Replace {
                        None
                    } else {
                        open.retry
                    },
                })
            }
            Err(error) => {
                open.error = Some(error);
                None
            }
        }
    }

    /// Gives up what the last frame drew, as a frame begins.
    pub(super) fn forget_frame(&self) {
        *self.buttons.borrow_mut() = None;
    }

    /// Notes where this frame drew the buttons.
    pub(super) fn drew_buttons(&self, buttons: IdentityButtons) {
        *self.buttons.borrow_mut() = Some(buttons);
    }

    /// The button a press at `position` landed on, where it landed on one.
    pub(super) fn press_at(&self, position: Position) -> Option<IdentityPress> {
        let buttons = (*self.buttons.borrow())?;
        if buttons.act.contains(position) {
            Some(IdentityPress::Act)
        } else if buttons.cancel.contains(position) {
            Some(IdentityPress::Cancel)
        } else {
            None
        }
    }

    /// The modal as a frame draws it, while it stands.
    pub(super) fn view(&self) -> Option<IdentityModalView<'_>> {
        let open = self.open.as_ref()?;
        let mut said = Vec::new();
        if let Some(problem) = &open.problem {
            said.push((refusal_sentence(&problem.cause), false));
            if !problem.remediation.is_empty() {
                said.push((problem.remediation.clone(), false));
            }
        }
        let ending = (
            format!("{} will end; {KEPT}", ending(open.blast_radius)),
            true,
        );
        if matches!(
            open.ask,
            Ask::Act(IdentityAct::Replace | IdentityAct::MoveToHardware)
        ) && let Some(current) = &self.current
        {
            said.push((current.clone(), false));
        }
        let heading = match open.ask {
            Ask::Act(IdentityAct::AllowSoftware(tier)) => {
                let risk = match tier {
                    SoftwareFallbackTier::System => SYSTEM_RISK,
                    SoftwareFallbackTier::File | SoftwareFallbackTier::Unknown => FILE_RISK,
                };
                said.push((risk.to_owned(), true));
                "Hardware identity is unavailable"
            }
            Ask::Retry => "This server's identity key could not be used",
            Ask::Act(IdentityAct::Replace) => {
                if let Some(target) = &open.upgrade_target {
                    said.push((format!("Create a new identity {target}."), false));
                }
                said.push(ending);
                said.push((REPLACEMENT_COST_EXPLANATION.to_owned(), false));
                said.push((LINGERING_AUTHORITY_WARNING.to_owned(), false));
                "This server's identity key is lost for good"
            }
            Ask::Act(IdentityAct::MoveToHardware) => {
                if let Some(target_label) = &open.upgrade_target {
                    said.push((
                        format!("A new identity will be created {target_label}."),
                        false,
                    ));
                    said.push((REPLACEMENT_COST_EXPLANATION.to_owned(), false));
                    said.push(ending);
                    said.push((LINGERING_AUTHORITY_WARNING.to_owned(), false));
                    "Upgrade identity"
                } else {
                    said.push((MOVES.to_owned(), false));
                    said.push(ending);
                    said.push((UNINTERRUPTED.to_owned(), false));
                    "Move to hardware"
                }
            }
        };
        Some(IdentityModalView {
            heading,
            said,
            act: open.ask.label(),
            on_act: open.on_act,
            acting: open.acting.is_some(),
            error: open.error.as_deref(),
        })
    }
}

/// What a new identity would end, counted: `2 peers, 1 remote, 3 relay
/// logins`.
fn ending(radius: IdentityBlastRadius) -> String {
    let counted = |count: u64, noun: &str| {
        if count == 1 {
            format!("1 {noun}")
        } else {
            format!("{count} {noun}s")
        }
    };
    format!(
        "{}, {}, {}",
        counted(radius.peers, "peer"),
        counted(radius.remotes, "remote"),
        counted(radius.relay_logins, "relay login")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn problem(disposition: IdentityProblemDisposition) -> IdentityKeyProblem {
        IdentityKeyProblem {
            disposition,
            hardware_backend: None,
            cause: "the TPM was cleared".to_owned(),
            remediation: String::new(),
            blast_radius: None,
        }
    }

    /// A modal asked to act, its act awaiting the Server's answer.
    fn acting() -> (IdentityModal, IdentityRequest) {
        let mut modal = IdentityModal::default();
        modal.open_problem(
            problem(IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier: SoftwareFallbackTier::System,
            }),
            IdentityBlastRadius::default(),
            IdentityUse::Serve,
        );
        modal.switch();
        let IdentityChoice::Act { request, .. } = modal.choose() else {
            panic!("the act is asked for");
        };
        (modal, request)
    }

    #[test]
    fn an_act_awaiting_its_answer_is_neither_cancelled_nor_replaced() {
        let (mut modal, request) = acting();
        modal.cancel();
        modal.open_problem(
            problem(IdentityProblemDisposition::ConfirmedPermanentLoss),
            IdentityBlastRadius::default(),
            IdentityUse::Redeem,
        );
        modal.open_move_to_hardware(IdentityBlastRadius::default());
        assert_eq!(modal.press(IdentityPress::Cancel), IdentityChoice::Nothing);
        assert_eq!(
            modal.view().map(|view| view.act),
            Some("Use platform credential store")
        );
        assert_eq!(
            modal.acted(request, Ok(())),
            Some(IdentityActed {
                act: IdentityAct::AllowSoftware(SoftwareFallbackTier::System),
                retry: Some(IdentityUse::Serve),
            })
        );
        assert!(!modal.is_open());
    }

    #[test]
    fn once_answered_a_modal_may_be_put_away_or_replaced_again() {
        let (mut modal, request) = acting();
        assert_eq!(modal.acted(request, Err("refused".to_owned())), None);
        modal.open_problem(
            problem(IdentityProblemDisposition::ConfirmedPermanentLoss),
            IdentityBlastRadius::default(),
            IdentityUse::Redeem,
        );
        assert_eq!(modal.view().map(|view| view.act), Some("Replace identity"));
        modal.cancel();
        assert!(!modal.is_open());
    }
}
