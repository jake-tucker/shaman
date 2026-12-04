//! The one guarded modal the TUI opens over this machine's own Server's
//! identity key (ADR-0096).
//!
//! Wherever a use of the key — `/serve` preparing Serving or issuing an
//! Invite, `/pair` or `/connect` redeeming one, `/relay` logging in — is
//! refused for want of it, the Server says why in kind
//! ([`IdentityKeyProblem`]), and this modal says what failed and what its
//! reader can do, offering only what that kind allows:
//!
//! - No hardware can keep a new key, and this machine may keep it in
//!   software instead: the risk of the strongest software that would, and
//!   allowing it (`Use platform credential store`, `Use owner-only file`).
//! - Something its reader can put right stands in the way — a locked login
//!   keychain, a TPM locked out: `Retry`, and nothing more. No plaintext file
//!   is offered over a locked keychain, and no new identity over a key that
//!   may yet be got: the command line keeps both, deliberately.
//! - The key is gone for good: what a new identity would end, and starting
//!   again with one (`Start again with a new identity`).
//!
//! Allowing software, or starting again, tries the use it interrupted again
//! at once, so the reader lands where they were going. `/serve`'s move of a
//! software-backed key to hardware is asked here too, saying what it ends.
//!
//! Each act that changes the Server's identity is guarded: the keys open on
//! `Cancel`, and the act is taken only with them moved onto it and Enter
//! pressed. Esc cancels, changing nothing.

use crate::protocol::{
    IdentityBlastRadius, IdentityKeyProblem, IdentityProblemDisposition, SoftwareFallbackTier,
};

/// What allowing the platform credential store risks, said before it is.
pub(super) const SYSTEM_RISK: &str = "Using the platform credential store keeps the key out of \
                                      backups, but it is loaded into memory and can be read by \
                                      same-user processes.";

/// What allowing an owner-only file risks, said before it is.
pub(super) const FILE_RISK: &str = "Using an owner-only file stores the plaintext private key on \
                                    disk in the data directory; it can travel with backups, \
                                    synced directories, and copies.";

/// What moving to hardware leaves standing, beside what it ends.
const KEPT: &str = "relay addresses and serve-through settings are kept";

/// What moving to hardware leaves running.
const UNINTERRUPTED: &str = "Sessions and turns running on this machine carry on.";

/// The use of the identity key a problem interrupted, tried again once it is
/// put right.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum IdentityUse {
    /// `/serve` preparing Serving.
    Serve,
    /// `/serve` issuing an Invite of the ways chosen.
    IssueInvite,
    /// `/pair` or `/connect` redeeming an Invite.
    Redeem,
    /// `/relay` logging in at the Relay at this address.
    RelayLogin(String),
}

/// What the Client's own Server is asked to do of its identity, confirmed
/// in the modal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IdentityAct {
    /// Let a new key be kept in this software, on this machine alone.
    AllowSoftware(SoftwareFallbackTier),
    /// Start again with a new identity, ending every Pairing and Relay Login.
    Reset,
    /// Replace the software-backed key with one in hardware, ending every
    /// Pairing and Relay Login.
    MoveToHardware,
}

/// One act the modal asked the Server for, told apart from every other so
/// its answer reaches only the modal that asked.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct IdentityRequest(u64);

/// What the modal asks its reader to choose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ask {
    /// Allow this software, or cancel.
    Fallback(SoftwareFallbackTier),
    /// Try again, or cancel.
    Retry,
    /// Start again with a new identity, or cancel.
    Reset,
    /// Move to hardware, or cancel.
    MoveToHardware,
}

impl Ask {
    /// What the button the modal's act is taken by says.
    fn label(self) -> &'static str {
        match self {
            Self::Fallback(SoftwareFallbackTier::System) => "Use platform credential store",
            Self::Fallback(_) => "Use owner-only file",
            Self::Retry => "Retry",
            Self::Reset => "Start again with a new identity",
            Self::MoveToHardware => "Move to hardware",
        }
    }

    /// Whether its act changes the Server's identity, so the keys open on
    /// `Cancel` and must be moved onto it.
    fn guarded(self) -> bool {
        !matches!(self, Self::Retry)
    }
}

/// What came of the reader pressing Enter in the modal.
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

/// The modal, while it stands.
#[derive(Clone, Debug, Default)]
pub(super) struct IdentityModal {
    open: Option<Open>,
    last_request: u64,
}

#[derive(Clone, Debug)]
struct Open {
    ask: Ask,
    /// What failed, where something did.
    problem: Option<IdentityKeyProblem>,
    /// What a new identity would end.
    blast_radius: IdentityBlastRadius,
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
    /// Opens the modal over `problem`, which stopped `retry` — standing over
    /// whatever modal stood before. What a new identity would end is the
    /// problem's own count where it says one, else `blast_radius`.
    pub(super) fn open_problem(
        &mut self,
        problem: IdentityKeyProblem,
        blast_radius: IdentityBlastRadius,
        retry: IdentityUse,
    ) {
        let ask = match problem.disposition {
            IdentityProblemDisposition::FallbackEligible {
                strongest_software_tier:
                    tier @ (SoftwareFallbackTier::System | SoftwareFallbackTier::File),
            } => Ask::Fallback(tier),
            IdentityProblemDisposition::ConfirmedPermanentLoss => Ask::Reset,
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
            problem: Some(problem),
            retry: Some(retry),
            on_act: !ask.guarded(),
            acting: None,
            error: None,
        });
    }

    /// Opens the modal asking whether to move the software-backed key to
    /// hardware, ending what `blast_radius` counts.
    pub(super) fn open_move_to_hardware(&mut self, blast_radius: IdentityBlastRadius) {
        self.open = Some(Open {
            ask: Ask::MoveToHardware,
            problem: None,
            blast_radius,
            retry: None,
            on_act: false,
            acting: None,
            error: None,
        });
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn close(&mut self) {
        self.open = None;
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
            Ask::Fallback(tier) => IdentityAct::AllowSoftware(tier),
            Ask::Reset => IdentityAct::Reset,
            Ask::MoveToHardware => IdentityAct::MoveToHardware,
        };
        self.last_request += 1;
        let request = IdentityRequest(self.last_request);
        open.acting = Some(request);
        open.error = None;
        IdentityChoice::Act { request, act }
    }

    /// Takes what the Server answered the act asked under `request`: done,
    /// the modal closes, answering the use to try again where there is one;
    /// refused, it says why and stays. An answer to an act this modal no
    /// longer awaits moves nothing.
    pub(super) fn acted(
        &mut self,
        request: IdentityRequest,
        result: Result<(), String>,
    ) -> Option<IdentityUse> {
        let open = self.open.as_mut()?;
        if open.acting != Some(request) {
            return None;
        }
        open.acting = None;
        match result {
            Ok(()) => self.open.take().and_then(|open| open.retry),
            Err(error) => {
                open.error = Some(error);
                None
            }
        }
    }

    /// The modal as a frame draws it, while it stands.
    pub(super) fn view(&self) -> Option<IdentityModalView<'_>> {
        let open = self.open.as_ref()?;
        let mut said = Vec::new();
        if let Some(problem) = &open.problem {
            said.push((sentence(&problem.cause), false));
            if !problem.remediation.is_empty() {
                said.push((problem.remediation.clone(), false));
            }
        }
        let heading = match open.ask {
            Ask::Fallback(tier) => {
                said.push((
                    match tier {
                        SoftwareFallbackTier::System => SYSTEM_RISK,
                        _ => FILE_RISK,
                    }
                    .to_owned(),
                    true,
                ));
                "Hardware identity is unavailable"
            }
            Ask::Retry => "This server's identity key could not be used",
            Ask::Reset => {
                said.push((
                    format!("{} will end; {KEPT}.", ending(open.blast_radius)),
                    true,
                ));
                "This server's identity key is lost for good"
            }
            Ask::MoveToHardware => {
                said.push((
                    "A new identity key is made in this machine's hardware, where it cannot be \
                     copied, and this one is let go of."
                        .to_owned(),
                    false,
                ));
                said.push((
                    format!("{} will end; {KEPT}.", ending(open.blast_radius)),
                    true,
                ));
                said.push((UNINTERRUPTED.to_owned(), false));
                "Move to hardware"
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

/// What a new identity would end, counted: `2 peers, 1 remote and 3 relay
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
        "{}, {} and {}",
        counted(radius.peers, "peer"),
        counted(radius.remotes, "remote"),
        counted(radius.relay_logins, "relay login")
    )
}

/// `text` as a sentence: its first letter capitalised and a full stop after
/// it, where it has none.
fn sentence(text: &str) -> String {
    let mut letters = text.trim().chars();
    let mut said = match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect::<String>(),
        None => return String::new(),
    };
    if !said.ends_with(['.', '!', '?']) {
        said.push('.');
    }
    said
}
