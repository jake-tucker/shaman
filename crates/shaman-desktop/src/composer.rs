//! The composer at the foot of the open Session's column: Rune's multiline editor, not a rich field (which would bind
//! ⌘B and ⌘I itself), in a box that grows with its draft, with the composer line over it and one button at its right.
//!
//! The keys are taken in the field's own key hook ([`key`]), which Rune runs before its editor sees them. Return
//! sends, or steers a working Turn; Alt+Return queues; Shift+Return, Ctrl+Return and Ctrl+J are a new line, and so is
//! ⌘Return on a Mac. Esc never leaves the field and never clears a draft: once under a working Turn it arms the
//! interrupt, a second stops, and any other key disarms. Nothing clears a draft by key. Prompt history hangs on the
//! draft's ends: ↑ with the caret at the very start recalls the Prompt before, ↓ at the very end the one after, since a
//! hook is told the caret's offset and not the wrapped row it stands on, and Rune's editor takes the caret to the
//! start on ↑ from the first row and to the end on ↓ from the last. PageUp and PageDown page the Transcript, and ⌘↓
//! (Ctrl+End off a Mac) follows the latest once the caret is at the draft's end. Tab is Rune's, and leaves the field
//! for the button.
//!
//! Who holds a draft: the editor holds it while it is edited, and the model holds its text and spans, handed over at
//! each change (`Window::composed`); the model hands a draft back where it changes one itself, as a recall or a send
//! does (`Window::show_draft`, [`Window::hand_draft_over`]). Where the view under the field is replaced the window
//! sets the editor's focus again, since Rune hands focus on; the button keeps focus where it was when pressed.
//!
//! What later surfaces add here stands in its own place: the completion list as the head of the box, hung from a
//! holder of no height over it (#870); the tray of pictures at the head of the box, a paste and a drop (#871); the
//! queued Prompts' cards over the composer (#872); an Approval in the composer's place (#873); and the reading under
//! the field beside the button (E7).

use std::time::Instant;

use rune::{Chord, KeyPlatform};
use rune::{El, Key, KeyEvent, LiveRegion, Mods, Tx, auto_grow, col, el, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::keys::{ComposerMode, INTERRUPT_CONFIRMATION_TIMEOUT};
use shaman_client_runtime::owed;
use shaman_protocol::PromptDelivery;

use crate::model::moment;
use crate::platform::Platform;
use crate::transcript::{COLUMN, viewport_key};
use crate::window::Window;

#[cfg(test)]
mod tests;

/// What the composer says while it is empty.
pub(crate) const PLACEHOLDER: &str = "Write a prompt";

/// What the composer's button says: sending, steering the Turn at work, or stopping it.
pub(crate) const SEND: &str = "Send";
pub(crate) const STEER: &str = "Steer";
pub(crate) const STOP: &str = "Stop";

/// The key Stop is pressed by, printed on it, and what it reads once one press has armed the interrupt.
pub(crate) const STOP_KEY: &str = "esc";
pub(crate) const STOP_ARMED: &str = "esc again";

/// How far the composer stands from the pane's sides and foot, in points: as far as the Transcript's rows do.
const INSET: f32 = 20.0;

/// How many lines the field shows at least, and at most before it scrolls inside.
const LINES: (usize, usize) = (1, 8);

/// Where the caret stands in a draft the model hands over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Caret {
    Start,
    End,
}

/// The composer: the composer line, then the box holding the field and, under it at its right, the button, in the
/// Session Content Column.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let field = text_input(&window.composer, kit.ty.body)
        .key("composer")
        .label("Prompt")
        .placeholder(PLACEHOLDER, kit.c.text_faint)
        .color(kit.c.text_base)
        .w_full()
        .min_w(0.0)
        .on_edit(|window: &mut Window| &mut window.composer)
        .on_input_change(|window: &mut Window, _| window.composed())
        .on_input_key(key);
    let foot = row()
        .key("composer-row")
        .w_full()
        .center_y()
        // The reading under the field (E7) stands before the button.
        .child(el().grow(1.0))
        .child(button(window, kit));
    let boxed = col()
        .key("composer-box")
        .w_full()
        .min_w(0.0)
        .padding(10.0)
        .gap(8.0)
        .radius(10.0)
        .fill(kit.c.layer_01)
        .border(1.0, kit.c.border_base)
        // A press anywhere in the box puts the keys in the field: on its padding, beside the button, or on the button
        // disabled, which takes no press of its own.
        .preserve_focus_on_press(true)
        .on_press(|window: &mut Window| window.composer.focused = true)
        .child(auto_grow(field, LINES.0, LINES.1))
        .child(foot);
    // It stands in the Session Content Column, no wider than its cap.
    col().w_full().px(INSET).pb(INSET).items_center().child(
        col()
            .key("composer-foot")
            .w_full()
            .max_w(COLUMN)
            .min_w(0.0)
            .gap(6.0)
            .child(line(window, kit))
            .child(boxed),
    )
}

/// The composer line, which says a refusal and what else the model has to say of the composer. It is a polite status
/// region, standing whether or not it says anything so that what it comes to say is announced.
fn line(window: &Window, kit: &Kit) -> El {
    let region = col()
        .key("composer-status")
        .w_full()
        .min_w(0.0)
        .role("status")
        .live_region(LiveRegion::Polite);
    match window.model.composer_line() {
        Some(said) => region.child(
            text(said.to_owned())
                .key("composer-line")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        ),
        None => region,
    }
}

/// The one button: Stop while a Turn works and nothing is typed, reading "esc again" once Esc has armed the
/// interrupt; Steer while a Turn works and something is; Send otherwise, disabled while the Session in view is on its
/// way or failed to open, as the model sends nothing to it then. A press leaves the keys where they were.
fn button(window: &Window, kit: &Kit) -> El {
    let button = match window.reads_as() {
        Reads::Stop { armed } => {
            let keys = if armed { STOP_ARMED } else { STOP_KEY };
            Button::new(STOP)
                .variant(if armed {
                    ButtonVariant::Contrast
                } else {
                    ButtonVariant::Outline
                })
                // Its key in words, fainter than its name, where a shortcut's label would draw Esc as a glyph.
                .label_with(move |font, ink| {
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(text(STOP).font(font).color(ink))
                        .child(
                            text(keys)
                                .key("composer-button-keys")
                                .font(font)
                                .color(ink)
                                .opacity(0.6),
                        )
                })
                .on_press(Window::stop)
        }
        Reads::Steer => Button::new(STEER)
            .variant(ButtonVariant::Contrast)
            .on_press(|window: &mut Window| window.submit(PromptDelivery::Steer)),
        Reads::Send => Button::new(SEND)
            .variant(ButtonVariant::Contrast)
            .on_press(|window: &mut Window| window.submit(PromptDelivery::Steer)),
        Reads::Waiting => Button::new(SEND)
            .variant(ButtonVariant::Contrast)
            .disabled(true),
    };
    button
        .control_size(ControlSize::Small)
        .build(kit)
        .key("composer-button")
        .preserve_focus_on_press(true)
}

/// What the composer's button reads as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Reads {
    Send,
    /// Send, disabled: the Session in view is on its way or failed to open, and nothing can be sent to it yet.
    Waiting,
    Steer,
    Stop {
        armed: bool,
    },
}

/// The platform's keys, as Rune resolves a chord for it.
fn keys_of(platform: Platform) -> KeyPlatform {
    match platform {
        Platform::Mac => KeyPlatform::Mac,
        Platform::Windows => KeyPlatform::Windows,
        Platform::Linux => KeyPlatform::Linux,
    }
}

/// Whether `ev` is `chord` as the window's platform says it.
fn is(window: &Window, ev: &KeyEvent, chord: &str) -> bool {
    Chord::parse(chord).is_ok_and(|chord| chord.matches_on(ev, keys_of(window.platform)))
}

/// Whether no modifier is held with the key.
fn bare(mods: Mods) -> bool {
    !(mods.shift || mods.alt || mods.ctrl || mods.cmd || mods.logo)
}

/// The composer's key hook, which Rune runs before its editor sees a key: whether the composer took it.
pub(crate) fn key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Esc never leaves the field and never clears the draft: the field takes it whether or not it has an interrupt to
    // arm or carry out.
    if ev.key == Key::Escape {
        window.interrupt();
        return true;
    }
    // Any other key disarms the interrupt, and then does what it does.
    window.disarm();
    if ev.key == Key::Enter {
        let mods = ev.mods;
        if mods.shift || mods.ctrl || mods.cmd || mods.logo {
            window.new_line();
        } else if mods.alt {
            window.submit(PromptDelivery::Queue);
        } else {
            window.submit(PromptDelivery::Steer);
        }
        return true;
    }
    if is(window, ev, "ctrl+j") {
        window.new_line();
        return true;
    }
    let caret = window.composer.focus;
    let collapsed = window.composer.anchor == caret;
    let at_end = collapsed && caret == window.composer.text.len();
    match ev.key {
        Key::PageUp | Key::PageDown if bare(ev.mods) => {
            let pages = if ev.key == Key::PageUp { -1 } else { 1 };
            if let Some(session) = window.model.open().reference() {
                tx.scroll_page(viewport_key(session), pages);
            }
            return true;
        }
        Key::Up if bare(ev.mods) && collapsed && caret == 0 => return window.recall(true),
        Key::Down if bare(ev.mods) && at_end => return window.recall(false),
        _ => {}
    }
    // Follow latest, once the caret is at the draft's end; before then the chord takes the caret there, as the
    // editor's own.
    let follow = match window.platform {
        Platform::Mac => "mod+down",
        Platform::Windows | Platform::Linux => "ctrl+end",
    };
    if at_end && is(window, ev, follow) {
        if let Some(session) = window.model.open().reference() {
            tx.scroll_to_bottom(viewport_key(session));
        }
        return true;
    }
    false
}

/// What the window does at the start of every frame for the composer: an interrupt armed too long ago lapses, as the
/// model says, so Stop reads as it did before. Answers whether anything changed.
pub(crate) fn poll(window: &mut Window, tx: &mut Tx) -> bool {
    let ComposerMode::InterruptConfirmation { armed_at, .. } = window.model.composer_mode() else {
        return false;
    };
    let lapses = armed_at + INTERRUPT_CONFIRMATION_TIMEOUT;
    let now = Instant::now();
    if now < lapses {
        tx.wake_after(lapses - now);
        return false;
    }
    window.apply(ClientEvent::Tick(moment()));
    true
}

impl Window {
    /// What the composer's button reads as now.
    pub(crate) fn reads_as(&self) -> Reads {
        if self.model.open().is_loading() {
            return Reads::Waiting;
        }
        if self.model.interrupt_target(false).is_none() {
            return Reads::Send;
        }
        if !self.composer.text.trim().is_empty() {
            return Reads::Steer;
        }
        Reads::Stop {
            armed: self.armed(),
        }
    }

    /// Whether one Esc has armed the interrupt.
    pub(crate) fn armed(&self) -> bool {
        matches!(
            self.model.composer_mode(),
            ComposerMode::InterruptConfirmation { .. }
        )
    }

    /// Esc: the interrupt's first press arms it, where there is anything to stop, and its second carries it out.
    fn interrupt(&mut self) {
        let act = if self.armed() {
            ReaderAct::ConfirmInterrupt(moment())
        } else {
            ReaderAct::RequestInterrupt(moment())
        };
        let applied = self.apply(ClientEvent::Reader(act));
        self.reply(owed::owed(applied));
        self.show_draft();
    }

    /// Stop, pressed: the interrupt armed where it is not, and carried out, as Esc twice would.
    fn stop(&mut self) {
        if !self.armed() {
            self.apply(ClientEvent::Reader(ReaderAct::RequestInterrupt(moment())));
        }
        self.interrupt();
    }

    /// Gives the keys back to the draft from an armed interrupt.
    fn disarm(&mut self) {
        if self.armed() {
            self.apply(ClientEvent::Reader(ReaderAct::CloseComposerMode));
        }
    }

    /// A line break where the caret is, handed to the model as any edit is.
    fn new_line(&mut self) {
        self.composer.insert("\n");
        self.composed();
    }

    /// Recalls the Prompt before the draft (`back`) or after it, which the model holds, and answers whether there was
    /// one: going back, the caret stands at the recalled Prompt's start, so ↑ again goes on back; going on, at its end.
    fn recall(&mut self, back: bool) -> bool {
        let key = self.model.draft_in_view();
        let draft = self.model.drafts_mut().draft_mut(key);
        let recalled = if back {
            draft.recall_previous()
        } else {
            draft.recall_next()
        };
        // The Attachments a recalled Prompt binds again are checked with their Server where pictures are (#871); the
        // window attaches none yet.
        if recalled.is_none() {
            return false;
        }
        self.hand_draft_over(if back { Caret::Start } else { Caret::End });
        true
    }

    /// Puts the draft of the Session in view in the composer as the model holds it, the caret at `caret`, the keys
    /// staying where they were.
    pub(crate) fn hand_draft_over(&mut self, caret: Caret) {
        let key = self.model.draft_in_view();
        let focused = self.composer.focused;
        self.composer = rune::TextEdit::new(self.model.drafts().text(&key));
        self.composer.focused = focused;
        if caret == Caret::Start {
            self.composer.set_caret(0);
        }
        self.composing = Some(key);
    }
}
