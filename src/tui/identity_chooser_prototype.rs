//! PROTOTYPE. Throwaway code for the wayfinder ticket "Prototype choosing an
//! identity at first use" (#1110, under the map #1105). It never reaches
//! main: nothing here is tested, and every probe result is made up.
//!
//! Three variants of the step in which a machine first gets its identity,
//! standing in front of the first use of the key (`/serve`, `/pair`,
//! `/connect`, `/relay`) and letting that use go on once a strategy is
//! chosen. The use is held, not lost: cancelling refuses it where its
//! overlay says so, and choosing lets it through.
//!
//! - A, "one answer": a small modal that says what Shaman will do and offers
//!   one button; the other choices are a key away.
//! - B, "ladder": all four strategies, strongest first, with what this
//!   machine cannot offer left in view and explained.
//! - C, "step": no modal. The step is drawn as the first step of the overlay
//!   the reader opened, and names each choice by where the key is kept.
//!
//! The bar along the bottom switches between them: F2/F3 the variant, F4 the
//! made-up machine, F5 how long the probe takes, F6 forgets the identity so
//! the step is asked again.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use super::{spinner, state::ApplicationTransition, text_layout::TextLayout};
use crate::theme::Theme;

/// The four strategies, strongest first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Strategy {
    Hardware87,
    Hardware65,
    Hybrid,
    Software,
}

const LADDER: [Strategy; 4] = [
    Strategy::Hardware87,
    Strategy::Hardware65,
    Strategy::Hybrid,
    Strategy::Software,
];

/// Whether a made-up machine offers a strategy.
#[derive(Clone, Copy, Debug)]
enum Offer {
    Yes,
    /// It could, and something stronger makes it pointless.
    Skipped(&'static str),
    /// It cannot, and why.
    No(&'static str),
}

/// One thing the probe asks of the machine, and what it finds.
#[derive(Clone, Copy, Debug)]
struct Probe {
    asking: &'static str,
    found: &'static str,
    good: bool,
}

/// A made-up machine: what its probe finds.
#[derive(Debug)]
struct Machine {
    key: &'static str,
    label: &'static str,
    /// "this Mac", "this PC".
    noun: &'static str,
    /// "the Secure Enclave", "the TPM".
    chip: &'static str,
    /// Where a software key is kept: "the macOS keychain".
    software: &'static str,
    /// What keeping a key there risks, finishing "no hardware guards it: …".
    risk: &'static str,
    offers: [Offer; 4],
    probes: &'static [Probe],
    /// What its reader could do to be offered something stronger.
    remedy: Option<&'static str>,
}

const KEYCHAIN_RISK: &str =
    "it is loaded into memory, where other software running as you can read it.";
const FILE_RISK: &str = "it is a plaintext file in Shaman's data directory, which can travel \
                         with backups, synced directories and copies.";

const OLD_MACOS: &str = "The Secure Enclave makes ML-DSA keys from macOS 26 on, and this Mac \
                         runs macOS 15.";
const OLD_TPM: &str = "This PC's TPM (2.0, revision 1.59) cannot make ML-DSA keys. TPMs can \
                       from revision 1.85 on.";
const TPM_DENIED: &str = "Shaman may not use this machine's TPM: /dev/tpmrm0 belongs to the \
                          group tss, and this user is not in it.";
const WHOLE_KEY: &str = "This machine's hardware keeps the whole key, so nothing weaker is \
                         offered.";
const NO_TPM: &str = "This machine has no TPM, so nothing in it can keep a key in hardware.";

const MACHINES: [Machine; 6] = [
    Machine {
        key: "mac",
        label: "Mac, macOS 27",
        noun: "this Mac",
        chip: "the Secure Enclave",
        software: "the macOS keychain",
        risk: KEYCHAIN_RISK,
        offers: [
            Offer::Yes,
            Offer::Skipped("This Mac's Secure Enclave makes the larger ML-DSA-87 key."),
            Offer::Skipped(WHOLE_KEY),
            Offer::Skipped(WHOLE_KEY),
        ],
        probes: &[
            Probe {
                asking: "Looking for a Secure Enclave",
                found: "Secure Enclave found",
                good: true,
            },
            Probe {
                asking: "Asking it for an ML-DSA-87 key",
                found: "It makes ML-DSA-87 keys",
                good: true,
            },
        ],
        remedy: None,
    },
    Machine {
        key: "mac-old",
        label: "Mac, macOS 15",
        noun: "this Mac",
        chip: "the Secure Enclave",
        software: "the macOS keychain",
        risk: KEYCHAIN_RISK,
        offers: [
            Offer::No(OLD_MACOS),
            Offer::No(OLD_MACOS),
            Offer::Yes,
            Offer::Yes,
        ],
        probes: &[
            Probe {
                asking: "Looking for a Secure Enclave",
                found: "Secure Enclave found",
                good: true,
            },
            Probe {
                asking: "Asking it for an ML-DSA key",
                found: "It makes no ML-DSA keys on macOS 15",
                good: false,
            },
            Probe {
                asking: "Asking it for a P-256 key",
                found: "It makes P-256 keys",
                good: true,
            },
        ],
        remedy: Some(
            "Updating to macOS 26 or later would let the Secure Enclave keep the whole key.",
        ),
    },
    Machine {
        key: "windows",
        label: "Windows 11, TPM without ML-DSA",
        noun: "this PC",
        chip: "the TPM",
        software: "the Windows credential store",
        risk: KEYCHAIN_RISK,
        offers: [
            Offer::No(OLD_TPM),
            Offer::No(OLD_TPM),
            Offer::Yes,
            Offer::Yes,
        ],
        probes: &[
            Probe {
                asking: "Looking for a TPM",
                found: "TPM found (2.0, revision 1.59)",
                good: true,
            },
            Probe {
                asking: "Asking it for an ML-DSA key",
                found: "It makes no ML-DSA keys",
                good: false,
            },
            Probe {
                asking: "Asking it for a P-256 key",
                found: "It makes P-256 keys",
                good: true,
            },
        ],
        remedy: Some("A firmware update from this PC's maker may one day bring ML-DSA to its TPM."),
    },
    Machine {
        key: "tpm-65",
        label: "PC whose TPM stops at ML-DSA-65",
        noun: "this PC",
        chip: "the TPM",
        software: "the Windows credential store",
        risk: KEYCHAIN_RISK,
        offers: [
            Offer::No("This PC's TPM makes ML-DSA-65 keys and not the larger ML-DSA-87."),
            Offer::Yes,
            Offer::Skipped(WHOLE_KEY),
            Offer::Skipped(WHOLE_KEY),
        ],
        probes: &[
            Probe {
                asking: "Looking for a TPM",
                found: "TPM found (2.0, revision 1.85)",
                good: true,
            },
            Probe {
                asking: "Asking it for an ML-DSA-87 key",
                found: "It makes no ML-DSA-87 keys",
                good: false,
            },
            Probe {
                asking: "Asking it for an ML-DSA-65 key",
                found: "It makes ML-DSA-65 keys",
                good: true,
            },
        ],
        remedy: None,
    },
    Machine {
        key: "linux-denied",
        label: "Linux, no access to the TPM",
        noun: "this machine",
        chip: "the TPM",
        software: "an owner-only file",
        risk: FILE_RISK,
        offers: [
            Offer::No(TPM_DENIED),
            Offer::No(TPM_DENIED),
            Offer::No(TPM_DENIED),
            Offer::Yes,
        ],
        probes: &[
            Probe {
                asking: "Looking for a TPM",
                found: "TPM found",
                good: true,
            },
            Probe {
                asking: "Opening it",
                found: "Shaman may not use it: this user is not in the group tss",
                good: false,
            },
        ],
        remedy: Some(
            "To use the TPM: run `sudo usermod -aG tss $USER`, log in again, and press r to \
             check again.",
        ),
    },
    Machine {
        key: "no-tpm",
        label: "No TPM (a virtual machine)",
        noun: "this machine",
        chip: "a TPM",
        software: "an owner-only file",
        risk: FILE_RISK,
        offers: [
            Offer::No(NO_TPM),
            Offer::No(NO_TPM),
            Offer::No(NO_TPM),
            Offer::Yes,
        ],
        probes: &[Probe {
            asking: "Looking for a TPM",
            found: "No TPM found",
            good: false,
        }],
        remedy: None,
    },
];

const VARIANTS: [(&str, &str); 3] = [("A", "one answer"), ("B", "ladder"), ("C", "step")];

const PROBE_TIMES: [(u64, &str); 4] = [
    (200, "0.2 s"),
    (1_500, "1.5 s"),
    (5_000, "5 s"),
    (15_000, "15 s"),
];

/// How long into a probe the wait is owned up to.
const SLOW: Duration = Duration::from_secs(2);
/// How long into a probe it is said to have gone wrong.
const TOO_LONG: Duration = Duration::from_secs(8);

impl Machine {
    fn offer(&self, strategy: Strategy) -> Offer {
        self.offers[LADDER
            .iter()
            .position(|rung| *rung == strategy)
            .unwrap_or(0)]
    }

    fn offered(&self) -> Vec<Strategy> {
        LADDER
            .into_iter()
            .filter(|strategy| matches!(self.offer(*strategy), Offer::Yes))
            .collect()
    }

    /// The strongest strategy it offers: software, at the least.
    fn strongest(&self) -> Strategy {
        self.offered()
            .first()
            .copied()
            .unwrap_or(Strategy::Software)
    }

    /// Why nothing stronger than its strongest is offered, said once.
    fn why_not_stronger(&self) -> Option<&'static str> {
        LADDER
            .into_iter()
            .take_while(|strategy| *strategy != self.strongest())
            .find_map(|strategy| match self.offer(strategy) {
                Offer::No(why) => Some(why),
                Offer::Yes | Offer::Skipped(_) => None,
            })
    }

    /// The chip's name, opening a sentence.
    fn chip_capitalised(&self) -> String {
        let mut chip = self.chip.to_owned();
        if let Some(first) = chip.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        chip
    }
}

impl Strategy {
    /// The name the ladder gives it: what it is made of.
    fn technical(self) -> &'static str {
        match self {
            Self::Hardware87 => "ML-DSA-87 in hardware",
            Self::Hardware65 => "ML-DSA-65 in hardware",
            Self::Hybrid => "Hybrid: P-256 in hardware and ML-DSA-87 in software",
            Self::Software => "ML-DSA-87 in software alone",
        }
    }

    /// Its technical name, in the middle of a sentence.
    fn technical_inline(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid: P-256 in hardware and ML-DSA-87 in software",
            other => other.technical(),
        }
    }

    /// The name variant A gives it: what its reader gets.
    fn plain(self, machine: &Machine) -> String {
        match self {
            Self::Hardware87 | Self::Hardware65 => format!("One key that {} keeps", machine.chip),
            Self::Hybrid => format!("Two keys: one in {}, one in software", machine.chip),
            Self::Software => "One key, kept in software alone".to_owned(),
        }
    }

    /// The name variant C gives it: where the key is kept.
    fn place(self, machine: &Machine) -> String {
        match self {
            Self::Hardware87 | Self::Hardware65 => format!("In {}", machine.chip),
            Self::Hybrid => format!("Split between {} and {}", machine.chip, machine.software),
            Self::Software => format!("In {} alone", machine.software),
        }
    }

    /// One line beneath its place, the algorithm last and quiet.
    fn in_short(self, machine: &Machine) -> String {
        match self {
            Self::Hardware87 => "Made in the chip and never let out of it, so nothing can copy \
                                 it. (ML-DSA-87)"
                .to_owned(),
            Self::Hardware65 => "Made in the chip and never let out of it, so nothing can copy \
                                 it. (ML-DSA-65)"
                .to_owned(),
            Self::Hybrid => format!(
                "Two keys that must both sign: one {} keeps, one Shaman keeps. (P-256 with \
                 ML-DSA-87)",
                machine.chip
            ),
            Self::Software => {
                "Keys may be extracted from a compromised machine. (ML-DSA-87)".to_owned()
            }
        }
    }

    /// The whole of it, for someone who has never heard of ML-DSA.
    fn explained(self, machine: &Machine) -> String {
        let (chip, noun) = (machine.chip, machine.noun);
        match self {
            Self::Hardware87 => format!(
                "One key, made inside {chip} and never let out of it: {chip} signs for Shaman, \
                 and nothing can copy the key off {noun}, a backup included. It is an ML-DSA-87 \
                 key, the strongest of the new kinds built to hold against quantum computers."
            ),
            Self::Hardware65 => format!(
                "One key, made inside {chip} and never let out of it: {chip} signs for Shaman, \
                 and nothing can copy the key off {noun}, a backup included. It is an ML-DSA-65 \
                 key: one size down from ML-DSA-87, and built to hold against quantum computers \
                 all the same."
            ),
            Self::Hybrid => format!(
                "Two keys, and both must sign every time. {} keeps the first, a P-256 key, \
                 which nothing can copy off {noun}. Shaman keeps the second, an ML-DSA-87 key, \
                 in {}. To pass as {noun}, someone would have to break P-256 and steal the \
                 second key as well; and if quantum computers ever break P-256, the second \
                 still holds.",
                machine.chip_capitalised(),
                machine.software
            ),
            Self::Software => format!(
                "One ML-DSA-87 key, kept in {}. It holds against quantum computers as well as \
                 any, but no hardware guards it: {}",
                machine.software, machine.risk
            ),
        }
    }

    /// What is said while its key is made.
    fn making(self, machine: &Machine) -> String {
        match self {
            Self::Hardware87 | Self::Hardware65 => {
                format!("Making this machine's identity in {}…", machine.chip)
            }
            Self::Hybrid => format!(
                "Making this machine's identity in {} and in {}…",
                machine.chip, machine.software
            ),
            Self::Software => format!("Making this machine's identity in {}…", machine.software),
        }
    }

    fn making_takes(self) -> Duration {
        Duration::from_millis(match self {
            Self::Hardware87 | Self::Hardware65 => 1_200,
            Self::Hybrid => 1_500,
            Self::Software => 400,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    Probing,
    Choosing,
    /// Software alone, asked for: whether the keys are on the act.
    Consenting {
        on_act: bool,
    },
    Making(Strategy, Instant),
}

#[derive(Clone, Debug)]
struct Open {
    /// The title of the overlay whose use of the key is held.
    host: &'static str,
    /// What goes on once an identity is made: "serving".
    resumes: String,
    held: ApplicationTransition,
    began: Instant,
    stage: Stage,
    /// The strategy the keys are on.
    cursor: Strategy,
    /// Variant A: whether the other choices are shown.
    expanded: bool,
    /// Variant A: which of its three buttons the keys are on.
    button: usize,
}

/// What a key came to.
pub(super) enum Taken {
    /// Not the prototype's: the TUI takes it as it would.
    NotOurs,
    Redraw,
    /// The step was cancelled, and the use it held is refused.
    Cancelled(ApplicationTransition),
}

/// The step as a frame draws it.
pub(super) struct Drawn {
    pub(super) title: String,
    pub(super) lines: Vec<Line<'static>>,
    pub(super) width: u16,
    /// The least Rows the box takes, where it stands in for a host overlay.
    pub(super) min_height: u16,
}

#[derive(Clone, Debug)]
pub(super) struct IdentityChooserPrototype {
    variant: usize,
    machine: usize,
    probe: usize,
    chosen: Option<Strategy>,
    open: Option<Open>,
}

impl Default for IdentityChooserPrototype {
    fn default() -> Self {
        let env = |name: &str| std::env::var(name).unwrap_or_default().to_lowercase();
        let variant = env("SHAMAN_PROTOTYPE_VARIANT");
        let machine = env("SHAMAN_PROTOTYPE_MACHINE");
        let probe = env("SHAMAN_PROTOTYPE_PROBE");
        Self {
            variant: VARIANTS
                .iter()
                .position(|(key, _)| key.eq_ignore_ascii_case(&variant))
                .unwrap_or(0),
            machine: MACHINES
                .iter()
                .position(|candidate| candidate.key == machine)
                .unwrap_or(0),
            probe: PROBE_TIMES
                .iter()
                .position(|(_, label)| label.replace(' ', "") == probe.replace(' ', ""))
                .unwrap_or(1),
            chosen: None,
            open: None,
        }
    }
}

impl IdentityChooserPrototype {
    fn machine(&self) -> &'static Machine {
        &MACHINES[self.machine]
    }

    fn probe_takes(&self) -> Duration {
        Duration::from_millis(PROBE_TIMES[self.probe].0)
    }

    pub(super) fn has_identity(&self) -> bool {
        self.chosen.is_some()
    }

    pub(super) fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// Whether a frame drawn now differs from one drawn a moment later.
    pub(super) fn is_animating(&self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|open| matches!(open.stage, Stage::Probing | Stage::Making(..)))
    }

    /// Stands the step in front of `held`, a use of the identity key by the
    /// overlay titled `host`, after which `resumes` goes on.
    pub(super) fn open(
        &mut self,
        host: &'static str,
        resumes: String,
        held: ApplicationTransition,
    ) {
        self.open = Some(Open {
            host,
            resumes,
            held,
            began: Instant::now(),
            stage: Stage::Probing,
            cursor: self.machine().strongest(),
            expanded: false,
            button: 0,
        });
    }

    /// Probes again, as a change of variant, machine or probe time does.
    fn restart(&mut self) {
        let strongest = self.machine().strongest();
        if let Some(open) = self.open.as_mut() {
            open.began = Instant::now();
            open.stage = Stage::Probing;
            open.cursor = strongest;
            open.expanded = false;
            open.button = 0;
        }
    }

    /// Moves a probe that has run its time on to the choice.
    fn settle(&mut self) {
        let takes = self.probe_takes();
        let machine = self.machine();
        if let Some(open) = self.open.as_mut()
            && open.stage == Stage::Probing
            && open.began.elapsed() >= takes
        {
            open.cursor = machine.strongest();
            open.stage = match machine.offered().as_slice() {
                // Software alone is all there is: the one question, with
                // the keys on allowing it.
                [Strategy::Software] => Stage::Consenting { on_act: true },
                // Hardware keeps the whole key: nothing to choose, so the
                // key is made with no step drawn at all.
                [only] => Stage::Making(*only, Instant::now()),
                _ => Stage::Choosing,
            };
        }
    }

    /// Advances the step with the run loop's tick, answering the use it held
    /// once the identity is made.
    pub(super) fn tick(&mut self) -> Option<ApplicationTransition> {
        self.settle();
        let open = self.open.as_ref()?;
        let Stage::Making(strategy, since) = open.stage else {
            return None;
        };
        if since.elapsed() < strategy.making_takes() {
            return None;
        }
        self.chosen = Some(strategy);
        self.open.take().map(|open| open.held)
    }

    fn cancel(&mut self) -> Taken {
        match self.open.take() {
            Some(open) => Taken::Cancelled(open.held),
            None => Taken::Redraw,
        }
    }

    fn choose(&mut self, strategy: Strategy) {
        if let Some(open) = self.open.as_mut() {
            open.stage = if strategy == Strategy::Software {
                Stage::Consenting { on_act: false }
            } else {
                Stage::Making(strategy, Instant::now())
            };
        }
    }

    /// Moves the keys `by` rungs among `among`.
    fn step(&mut self, among: &[Strategy], by: isize) {
        if let Some(open) = self.open.as_mut()
            && !among.is_empty()
        {
            let at = among
                .iter()
                .position(|strategy| *strategy == open.cursor)
                .unwrap_or(0);
            let last = among.len() - 1;
            open.cursor = among[at.saturating_add_signed(by).min(last)];
        }
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Taken {
        if key.kind == KeyEventKind::Release {
            return if self.is_open() {
                Taken::Redraw
            } else {
                Taken::NotOurs
            };
        }
        match key.code {
            KeyCode::F(2) => {
                self.variant = (self.variant + VARIANTS.len() - 1) % VARIANTS.len();
                self.restart();
                return Taken::Redraw;
            }
            KeyCode::F(3) => {
                self.variant = (self.variant + 1) % VARIANTS.len();
                self.restart();
                return Taken::Redraw;
            }
            KeyCode::F(4) => {
                self.machine = (self.machine + 1) % MACHINES.len();
                self.restart();
                return Taken::Redraw;
            }
            KeyCode::F(5) => {
                self.probe = (self.probe + 1) % PROBE_TIMES.len();
                self.restart();
                return Taken::Redraw;
            }
            KeyCode::F(6) => {
                self.chosen = None;
                return Taken::Redraw;
            }
            _ => {}
        }
        if !self.is_open() {
            return Taken::NotOurs;
        }
        self.settle();
        let machine = self.machine();
        let variant = self.variant;
        let Some(open) = self.open.as_mut() else {
            return Taken::NotOurs;
        };
        let escapes = key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL);
        match open.stage {
            Stage::Probing => {
                if escapes {
                    return self.cancel();
                }
            }
            Stage::Making(..) => {}
            Stage::Consenting { on_act } => {
                // Where software alone is all this machine offers, nothing
                // was asked before this, so leaving it leaves the step.
                let only = machine.offered() == [Strategy::Software];
                let back = |prototype: &mut Self| {
                    if only {
                        prototype.cancel()
                    } else {
                        if let Some(open) = prototype.open.as_mut() {
                            open.stage = Stage::Choosing;
                        }
                        Taken::Redraw
                    }
                };
                let allow = |open: &mut Open| {
                    open.stage = Stage::Making(Strategy::Software, Instant::now());
                };
                if variant == 1 {
                    // The ladder asks for a letter, so Enter held down from
                    // the row above cannot allow it.
                    match key.code {
                        KeyCode::Char('y' | 'Y') => allow(open),
                        _ => return back(self),
                    }
                } else if escapes {
                    return back(self);
                } else {
                    match key.code {
                        KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                            open.stage = Stage::Consenting { on_act: !on_act };
                        }
                        KeyCode::Enter if on_act => allow(open),
                        KeyCode::Enter => return back(self),
                        KeyCode::Char('r') => self.restart(),
                        _ => {}
                    }
                }
            }
            Stage::Choosing => match (variant, key.code) {
                (_, KeyCode::Char('r')) => self.restart(),
                (0, _) if escapes && open.expanded => open.expanded = false,
                _ if escapes => return self.cancel(),
                (0, KeyCode::Left | KeyCode::BackTab) if !open.expanded => {
                    open.button = (open.button + 2) % 3;
                }
                (0, KeyCode::Right | KeyCode::Tab) if !open.expanded => {
                    open.button = (open.button + 1) % 3;
                }
                (0, KeyCode::Enter) if !open.expanded => match open.button {
                    0 => self.choose(machine.strongest()),
                    1 => open.expanded = true,
                    _ => return self.cancel(),
                },
                // The ladder lets the keys onto what is not offered, to be
                // read; the others move among what is.
                (1, KeyCode::Up) => self.step(&LADDER, -1),
                (1, KeyCode::Down) => self.step(&LADDER, 1),
                (_, KeyCode::Up) => self.step(&machine.offered(), -1),
                (_, KeyCode::Down) => self.step(&machine.offered(), 1),
                (_, KeyCode::Enter) => {
                    let cursor = open.cursor;
                    if matches!(machine.offer(cursor), Offer::Yes) {
                        self.choose(cursor);
                    }
                }
                _ => {}
            },
        }
        Taken::Redraw
    }

    /// What `/serve` says of the identity made, in place of what it says of
    /// a real one, and whether it warns.
    pub(super) fn standing(&self) -> Option<(String, bool)> {
        let machine = self.machine();
        let strategy = self.chosen?;
        Some(match strategy {
            Strategy::Hardware87 | Strategy::Hardware65 => (
                format!(
                    "Identity key is kept in {} ({})",
                    machine.chip,
                    strategy.technical()
                ),
                false,
            ),
            Strategy::Hybrid => (
                format!(
                    "Identity is two keys, one in {} and one in {} (hybrid)",
                    machine.chip, machine.software
                ),
                false,
            ),
            Strategy::Software => (
                format!(
                    "! Identity key is kept in software alone ({})",
                    machine.software
                ),
                true,
            ),
        })
    }

    /// The bar that switches between variants, machines and probe times.
    pub(super) fn switcher(&self) -> Line<'static> {
        let bar = Style::default().fg(Color::Black).bg(Color::Yellow);
        let (key, name) = VARIANTS[self.variant];
        let identity = match self.chosen {
            Some(strategy) => format!("F6 forget identity ({})", strategy.technical_inline()),
            None => "no identity yet".to_owned(),
        };
        Line::from(vec![
            Span::styled(
                " PROTOTYPE ",
                bar.add_modifier(Modifier::BOLD | Modifier::REVERSED),
            ),
            Span::styled(
                format!(
                    " F2 ◀ {key} ({name}) ▶ F3 · F4 {} · F5 probe {} · {identity} ",
                    self.machine().label,
                    PROBE_TIMES[self.probe].1
                ),
                bar,
            ),
        ])
    }

    pub(super) fn view(
        &self,
        main_width: u16,
        theme: &Theme,
        spinner_frame: usize,
    ) -> Option<Drawn> {
        let open = self.open.as_ref()?;
        // Where hardware keeps the whole key there is one choice, and no
        // step: the overlay beneath goes on saying it is preparing.
        if matches!(self.machine().offered().as_slice(), [only] if *only != Strategy::Software) {
            return None;
        }
        let view = View {
            open,
            machine: self.machine(),
            takes: self.probe_takes(),
            theme,
            spinner: spinner::frame(spinner_frame),
        };
        Some(match self.variant {
            0 => view.one_answer(main_width),
            1 => view.ladder(main_width),
            _ => view.step(main_width),
        })
    }
}

/// What every variant draws from.
struct View<'a> {
    open: &'a Open,
    machine: &'static Machine,
    takes: Duration,
    theme: &'a Theme,
    spinner: &'static str,
}

fn wrapped(text: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    TextLayout::new(text, width)
        .rows()
        .map(|row| Line::styled(row.text.to_owned(), style))
        .collect()
}

fn indented(text: &str, indent: u16, width: u16, style: Style) -> Vec<Line<'static>> {
    TextLayout::new(text, width.saturating_sub(indent))
        .rows()
        .map(|row| {
            Line::styled(
                format!("{}{}", " ".repeat(usize::from(indent)), row.text),
                style,
            )
        })
        .collect()
}

fn keys(keys: &[&str], width: u16, style: Style) -> Vec<Line<'static>> {
    wrapped(&keys.join(" · "), width, style)
}

impl View<'_> {
    fn bold(&self) -> Style {
        self.theme.text.primary.add_modifier(Modifier::BOLD)
    }

    fn button(&self, label: &str, focused: bool) -> Span<'static> {
        if focused {
            Span::styled(format!("[ {label} ]"), self.theme.selection.focused)
        } else {
            Span::styled(format!("  {label}  "), self.theme.text.primary)
        }
    }

    /// What a probe that is taking its time owns up to.
    fn waiting(&self, width: u16) -> Vec<Line<'static>> {
        let elapsed = self.open.began.elapsed();
        let mut lines = Vec::new();
        if elapsed >= TOO_LONG {
            lines.extend(wrapped(
                &format!(
                    "{} has not answered for {} seconds, far longer than it should take. \
                     Nothing has been made or changed, and Esc leaves.",
                    self.machine.chip_capitalised(),
                    elapsed.as_secs()
                ),
                width,
                self.theme.feedback.warning,
            ));
        } else if elapsed >= SLOW {
            lines.extend(wrapped(
                &format!(
                    "Still waiting on {}, which can be slow while the machine is busy.",
                    self.machine.chip
                ),
                width,
                self.theme.text.subdued,
            ));
        }
        lines
    }

    /// How many of the machine's probes have answered, shared out evenly
    /// over the time the probe takes.
    fn probes_answered(&self) -> usize {
        if self.open.stage != Stage::Probing {
            return self.machine.probes.len();
        }
        let share = self.open.began.elapsed().as_secs_f64() / self.takes.as_secs_f64().max(0.001);
        // Truncation is the point: a probe answers once its share has passed.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let answered = (share * self.machine.probes.len() as f64) as usize;
        answered.min(self.machine.probes.len())
    }

    /// What the guarded question says before software alone is allowed.
    fn consent(&self, width: u16) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if let Some(why) = self.machine.why_not_stronger()
            && self.machine.strongest() == Strategy::Software
        {
            lines.extend(wrapped(why, width, self.theme.text.primary));
        }
        lines.extend(wrapped(
            &Strategy::Software.explained(self.machine),
            width,
            self.theme.feedback.warning,
        ));
        if let Some(remedy) = self.machine.remedy
            && self.machine.strongest() == Strategy::Software
        {
            lines.extend(wrapped(remedy, width, self.theme.text.subdued));
        }
        lines
    }

    fn consent_buttons(&self, on_act: bool) -> Line<'static> {
        Line::from(vec![
            self.button("Use software alone", on_act),
            Span::raw("  "),
            self.button("Cancel", !on_act),
        ])
    }

    /// Variant A: a small modal with one answer and one button.
    fn one_answer(&self, main_width: u16) -> Drawn {
        let width = main_width.saturating_sub(4).min(78);
        let inner = width.saturating_sub(2);
        let machine = self.machine;
        let strongest = machine.strongest();
        let mut lines = vec![Line::styled(
            format!("{} has no identity yet", machine.chip_noun()),
            self.bold(),
        )];
        lines.extend(wrapped(
            &format!(
                "Other machines know this one by a key it keeps. Shaman makes that key once, \
                 now, and then {} goes on.",
                self.open.resumes
            ),
            inner,
            self.theme.text.primary,
        ));
        lines.push(Line::default());
        match self.open.stage {
            Stage::Probing => {
                lines.push(Line::styled(
                    format!(
                        "{} Checking what {} can keep a key in…",
                        self.spinner, machine.noun
                    ),
                    self.theme.text.primary,
                ));
                lines.extend(self.waiting(inner));
                lines.extend(keys(&["Esc cancel"], inner, self.theme.text.subdued));
            }
            Stage::Making(strategy, _) => {
                lines.push(Line::styled(
                    format!("{} {}", self.spinner, strategy.making(machine)),
                    self.theme.text.primary,
                ));
            }
            Stage::Consenting { on_act } => {
                lines.push(Line::styled(
                    "Keep this machine's identity in software alone?",
                    self.bold(),
                ));
                lines.extend(self.consent(inner));
                lines.push(Line::default());
                lines.push(self.consent_buttons(on_act));
                lines.extend(keys(
                    &["←→ choose", "Enter confirm", "r check again", "Esc cancel"],
                    inner,
                    self.theme.text.subdued,
                ));
            }
            Stage::Choosing if !self.open.expanded => {
                lines.push(Line::styled(
                    format!(
                        "Shaman will make it as: {}",
                        lowercase_first(&strongest.plain(machine))
                    ),
                    self.bold(),
                ));
                lines.extend(wrapped(
                    &strongest.explained(machine),
                    inner,
                    self.theme.text.primary,
                ));
                if let Some(why) = machine.why_not_stronger() {
                    lines.push(Line::default());
                    lines.extend(wrapped(
                        &format!("Why not one key in hardware? {why}"),
                        inner,
                        self.theme.text.subdued,
                    ));
                }
                lines.push(Line::default());
                lines.push(Line::from(vec![
                    self.button("Continue", self.open.button == 0),
                    Span::raw("  "),
                    self.button("Other choices", self.open.button == 1),
                    Span::raw("  "),
                    self.button("Cancel", self.open.button == 2),
                ]));
                lines.extend(keys(
                    &["Enter continue", "←→ choose", "Esc cancel"],
                    inner,
                    self.theme.text.subdued,
                ));
            }
            Stage::Choosing => {
                lines.push(Line::styled(
                    format!("How should {} keep its identity?", machine.noun),
                    self.bold(),
                ));
                for strategy in machine.offered() {
                    let selected = strategy == self.open.cursor;
                    let marker = if selected { "› " } else { "  " };
                    let note = if strategy == strongest {
                        "  strongest here"
                    } else if strategy == Strategy::Software {
                        "  asks first"
                    } else {
                        ""
                    };
                    let style = if selected {
                        self.theme.selection.focused
                    } else {
                        self.theme.text.primary
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{marker}{}", strategy.plain(machine)), style),
                        Span::styled(note, self.theme.text.subdued),
                    ]));
                }
                lines.push(Line::default());
                lines.extend(wrapped(
                    &self.open.cursor.explained(machine),
                    inner,
                    self.theme.text.primary,
                ));
                if let Some(why) = machine.why_not_stronger() {
                    lines.extend(wrapped(
                        &format!("Not on offer here: one key in hardware. {why}"),
                        inner,
                        self.theme.text.subdued,
                    ));
                }
                lines.extend(keys(
                    &["↑↓ choose", "Enter confirm", "Esc back"],
                    inner,
                    self.theme.text.subdued,
                ));
            }
        }
        Drawn {
            title: " This machine's identity ".to_owned(),
            lines,
            width,
            min_height: 0,
        }
    }

    /// Variant B: every rung in view, strongest first, with a pane beneath
    /// explaining the one the keys are on.
    fn ladder(&self, main_width: u16) -> Drawn {
        let width = main_width.saturating_sub(4).min(96);
        let inner = width.saturating_sub(2);
        let machine = self.machine;
        let strongest = machine.strongest();
        let probing = self.open.stage == Stage::Probing;
        let mut lines = wrapped(
            &format!(
                "How {} proves it is itself to other machines. Strongest first, and Enter takes \
                 the one marked; then {} goes on.",
                machine.noun, self.open.resumes
            ),
            inner,
            self.theme.text.primary,
        );
        lines.push(Line::default());
        // Each rung answers as its share of the probe's time passes.
        let share = self.open.began.elapsed().as_secs_f64() / self.takes.as_secs_f64().max(0.001);
        for (rung, strategy) in LADDER.into_iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let answered = !probing || share >= (rung + 1) as f64 / LADDER.len() as f64;
            let offer = machine.offer(strategy);
            let status = if !answered {
                format!("{} checking", self.spinner)
            } else {
                match offer {
                    Offer::Yes if strategy == strongest => "strongest here".to_owned(),
                    Offer::Yes if strategy == Strategy::Software => {
                        "offered, asks first".to_owned()
                    }
                    Offer::Yes => "offered".to_owned(),
                    Offer::Skipped(_) => "not needed here".to_owned(),
                    Offer::No(_) => "not on this machine".to_owned(),
                }
            };
            let selected = !probing && strategy == self.open.cursor;
            let marker = if selected { "› " } else { "  " };
            let name = format!("{marker}{}  {}", rung + 1, strategy.technical());
            let room = usize::from(inner).saturating_sub(status.width());
            let gap = room.saturating_sub(name.width());
            let style = if selected {
                self.theme.selection.focused
            } else if answered && matches!(offer, Offer::Yes) {
                self.theme.text.primary
            } else {
                self.theme.text.subdued
            };
            lines.push(Line::styled(
                format!("{name}{}{status}", " ".repeat(gap)),
                style,
            ));
        }
        lines.push(Line::styled(
            "─".repeat(usize::from(inner)),
            self.theme.text.subdued,
        ));
        match self.open.stage {
            Stage::Probing => {
                lines.extend(wrapped(
                    &format!(
                        "Checking what {} can do. Nothing is made or changed until you choose.",
                        machine.noun
                    ),
                    inner,
                    self.theme.text.subdued,
                ));
                lines.extend(self.waiting(inner));
                lines.extend(keys(&["Esc cancel"], inner, self.theme.text.subdued));
            }
            Stage::Making(strategy, _) => {
                lines.push(Line::styled(
                    format!("{} {}", self.spinner, strategy.making(machine)),
                    self.theme.text.primary,
                ));
            }
            Stage::Consenting { .. } => {
                lines.extend(self.consent(inner));
                lines.push(Line::styled(
                    "Press y to keep the key in software alone, or any other key to go back.",
                    self.bold(),
                ));
            }
            Stage::Choosing => {
                let cursor = self.open.cursor;
                match machine.offer(cursor) {
                    Offer::Yes => lines.extend(wrapped(
                        &cursor.explained(machine),
                        inner,
                        self.theme.text.primary,
                    )),
                    Offer::Skipped(why) => lines.extend(wrapped(
                        &format!("Not needed here. {why}"),
                        inner,
                        self.theme.text.primary,
                    )),
                    Offer::No(why) => {
                        lines.extend(wrapped(
                            &format!("Not on this machine. {why}"),
                            inner,
                            self.theme.text.primary,
                        ));
                        if let Some(remedy) = machine.remedy {
                            lines.extend(wrapped(remedy, inner, self.theme.text.subdued));
                        }
                    }
                }
                lines.push(Line::default());
                let enter = if matches!(machine.offer(cursor), Offer::Yes) {
                    "Enter use this one"
                } else {
                    "Enter nothing to use here"
                };
                lines.extend(keys(
                    &["↑↓ read each", enter, "r check again", "Esc cancel"],
                    inner,
                    self.theme.text.subdued,
                ));
            }
        }
        Drawn {
            title: format!(
                " This machine's identity · before{}",
                self.open.host.to_lowercase()
            ),
            lines,
            width,
            min_height: 0,
        }
    }

    /// Variant C: the first step of the overlay the reader opened, in that
    /// overlay's own box, naming each choice by where the key is kept.
    fn step(&self, main_width: u16) -> Drawn {
        let width = main_width.saturating_sub(4).min(96);
        let inner = width.saturating_sub(2);
        let machine = self.machine;
        let strongest = machine.strongest();
        let mut lines = vec![Line::styled("First, this machine's identity", self.bold())];
        let answered = self.probes_answered();
        let found = |probe: &Probe| {
            let (mark, style) = if probe.good {
                ("✓", self.theme.feedback.success)
            } else {
                ("–", self.theme.text.subdued)
            };
            Line::styled(format!("{mark} {}", probe.found), style)
        };
        match self.open.stage {
            Stage::Probing => {
                lines.extend(machine.probes.iter().take(answered).map(found));
                if let Some(probe) = machine.probes.get(answered) {
                    lines.push(Line::styled(
                        format!("{} {}…", self.spinner, probe.asking),
                        self.theme.text.primary,
                    ));
                }
                lines.extend(self.waiting(inner));
                lines.push(Line::default());
                lines.extend(keys(&["Esc cancel"], inner, self.theme.text.subdued));
            }
            Stage::Making(strategy, _) => {
                lines.extend(machine.probes.iter().map(found));
                lines.push(Line::styled(
                    format!("{} {}", self.spinner, strategy.making(machine)),
                    self.theme.text.primary,
                ));
            }
            Stage::Consenting { on_act } => {
                lines.push(Line::styled(
                    format!("Keep the key in {} alone?", machine.software),
                    self.bold(),
                ));
                lines.extend(self.consent(inner));
                lines.push(Line::default());
                lines.push(self.consent_buttons(on_act));
                lines.extend(keys(
                    &["←→ choose", "Enter confirm", "r check again", "Esc back"],
                    inner,
                    self.theme.text.subdued,
                ));
            }
            Stage::Choosing => {
                // What the probe found is one quiet Row once it is over.
                let summary = machine
                    .probes
                    .iter()
                    .map(|probe| probe.found)
                    .collect::<Vec<_>>()
                    .join(" · ");
                lines.extend(wrapped(&summary, inner, self.theme.text.subdued));
                lines.push(Line::default());
                lines.push(Line::styled(
                    format!(
                        "Where should {} keep the key other machines know it by?",
                        machine.noun
                    ),
                    self.bold(),
                ));
                for strategy in machine.offered() {
                    let selected = strategy == self.open.cursor;
                    let marker = if selected { "› " } else { "  " };
                    let note = if strategy == Strategy::Software {
                        "  asks first"
                    } else if strategy == strongest {
                        "  recommended"
                    } else {
                        ""
                    };
                    let style = if selected {
                        self.theme.selection.focused
                    } else {
                        self.theme.text.primary
                    };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{marker}{}", strategy.place(machine)), style),
                        Span::styled(note, self.theme.text.subdued),
                    ]));
                    lines.extend(indented(
                        &strategy.in_short(machine),
                        4,
                        inner,
                        self.theme.text.subdued,
                    ));
                }
                if let Some(why) = machine.why_not_stronger() {
                    let remedy = machine.remedy.unwrap_or_default();
                    lines.push(Line::default());
                    lines.extend(wrapped(
                        format!("{why} {remedy}").trim_end(),
                        inner,
                        self.theme.text.subdued,
                    ));
                }
                lines.push(Line::default());
                lines.extend(keys(
                    &["↑↓ choose", "Enter confirm", "r check again", "Esc cancel"],
                    inner,
                    self.theme.text.subdued,
                ));
            }
        }
        Drawn {
            title: self.open.host.to_owned(),
            lines,
            width,
            // The Rows `/serve`, `/connect` and `/relay` give their own box.
            min_height: 18,
        }
    }
}

impl Machine {
    /// "This Mac", opening a sentence.
    fn chip_noun(&self) -> String {
        let mut noun = self.noun.to_owned();
        if let Some(first) = noun.get_mut(0..1) {
            first.make_ascii_uppercase();
        }
        noun
    }
}

fn lowercase_first(text: &str) -> String {
    let mut text = text.to_owned();
    if let Some(first) = text.get_mut(0..1) {
        first.make_ascii_lowercase();
    }
    text
}

/// What a command with no one at its screen says in place of the step: the
/// default is taken and named, with the flag that chooses otherwise. Printed
/// for every made-up machine by `SHAMAN_PROTOTYPE_NO_TERMINAL=1 shaman`.
pub fn no_terminal_said() -> String {
    let mut said = String::from(
        "PROTOTYPE: what `shaman serve invite` or `shaman relay login` says on standard error \
         the first time it needs this machine's identity, with no terminal to ask at.\n",
    );
    for machine in &MACHINES {
        let strongest = machine.strongest();
        said.push_str(&format!("\n── {} ──\n", machine.label));
        said.push_str("$ shaman serve invite\n");
        if strongest == Strategy::Software {
            let why = machine.why_not_stronger().unwrap_or_default();
            said.push_str(&format!(
                "shaman: this machine has no identity yet, and none was made.\n\
                 shaman: {why}\n\
                 shaman: the one identity it can have is {}, kept in {}, where no hardware \
                 guards it: {}\n",
                Strategy::Software.technical_inline(),
                machine.software,
                machine.risk
            ));
            if let Some(remedy) = machine.remedy {
                said.push_str(&format!(
                    "shaman: {}\n",
                    remedy.replace(", and press r to check again", ", and run this again")
                ));
            }
            said.push_str(
                "shaman: to allow it, run this again with `--identity software`.\n(exit status 3)\n",
            );
            continue;
        }
        said.push_str(&format!(
            "shaman: this machine had no identity, so one was made: {} ({}).\n",
            lowercase_first(&strongest.plain(machine)),
            strongest.technical_inline()
        ));
        if let Some(why) = machine.why_not_stronger() {
            said.push_str(&format!(
                "shaman: nothing stronger is on offer here. {why}\n"
            ));
        }
        let weaker = machine
            .offered()
            .into_iter()
            .filter(|strategy| *strategy != strongest)
            .map(|strategy| match strategy {
                Strategy::Hardware87 => "hardware-87",
                Strategy::Hardware65 => "hardware-65",
                Strategy::Hybrid => "hybrid",
                Strategy::Software => "software",
            })
            .collect::<Vec<_>>();
        said.push_str("shaman: `shaman identity show` says more.");
        if !weaker.is_empty() {
            said.push_str(&format!(
                " To have chosen otherwise, `--identity {}` before the first use.",
                weaker.join("|")
            ));
        }
        said.push_str("\nshaman-invite-v2:… (the invite, on standard output)\n");
    }
    said
}
