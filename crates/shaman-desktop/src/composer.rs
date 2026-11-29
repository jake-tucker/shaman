//! The composer at the foot of the open Session's column, and in the middle of the Landing ([`composer`], one element
//! wherever it stands): Rune's multiline editor, not a rich field (which would bind ⌘B and ⌘I itself), in a box that
//! grows with its draft, with the composer line over it and one button at its right.
//!
//! The keys are taken in the field's own key hook ([`key`]), which Rune runs before its editor sees them. Return
//! sends, or steers a working Turn; Alt+Return queues; Shift+Return, Ctrl+Return and Ctrl+J are a new line, and so is
//! ⌘Return on a Mac. Esc never leaves the field and never clears a draft: once, where there is something to interrupt,
//! it arms the interrupt, which the composer line then says in the model's words; a second stops, held Esc repeats
//! nothing, and any other key disarms. An armed interrupt lapses when the model says, timed on Rune's frame clock
//! ([`poll`]). Nothing clears a draft by key.
//!
//! The keys rest in the field while the reader reads, so a press on the Transcript leaves them there, and a selection
//! made in the Transcript is the latest of the two: it collapses one in the field ([`Window::transcript_selected`]),
//! and ⌘C or Ctrl+C with nothing selected in the field copies what is selected in the Transcript. ⌘A and Shift with an
//! arrow act on the draft, not on a selection in the Transcript, since the field holds the keys; what a screen reader
//! and the keyboard reach in the Transcript is E16's.
//!
//! Prompt history hangs on the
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

use std::time::{Duration, Instant};

use rune::{Chord, KeyPlatform};
use rune::{El, Key, KeyEvent, LiveRegion, Mods, Tx, auto_grow, col, el, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::entrance::{ClientEvent, ReaderAct};
use shaman_client_model::keys::{ComposerAct, ComposerMode, Moment};
use shaman_client_runtime::owed;
use shaman_protocol::PromptDelivery;

use crate::approval::{APPROVAL_WAY_BACK_KEY, way_back_label, way_back_text};
use crate::platform::Platform;
use crate::theme::{self, Styles};
use crate::transcript::{COLUMN, viewport_key};
use crate::window::Window;

#[cfg(test)]
mod tests;

/// What the composer says while it is empty.
pub(crate) const PLACEHOLDER: &str = "Write a prompt";

/// What the composer's button says: what Return does, sending or steering the Turn at work, or stopping what works.
pub(crate) const SEND: &str = "Send";
pub(crate) const STEER: &str = "Steer";
pub(crate) const STOP: &str = "Stop";

/// The key Stop is pressed by, printed on it and said by the composer line, and what Stop reads once one press has
/// armed the interrupt.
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

/// The composer at the foot of the Session Content Column, no wider than its cap: the composer line, then the box
/// holding the field and, under it at its right, the button.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    // It stands in the Session Content Column, no wider than its cap.
    col()
        .w_full()
        .px(INSET)
        .pb(INSET)
        .items_center()
        .child(composer(window, kit).max_w(COLUMN))
}

/// The foot of an open Session's content column: queued Prompts (on non-Subagent
/// Sessions) and the docked Subagent Picker (while open) stacked above the
/// standing Approval panel (in the composer's or Subagent bar's place), the
/// Subagent bar (for a Subagent's Session), or the composer itself.
pub(crate) fn session_foot(window: &Window, styles: &Styles) -> El {
    let kit = &styles.kit;
    let mut stack = col().key("session-foot").w_full().max_w(COLUMN).gap(6.0);
    if !window.model.is_subagent_session()
        && let Some(queue) = queued_prompts(window, kit)
    {
        stack = stack.child(queue);
    }
    if let Some(picker) = crate::subagent::picker_view(window, kit) {
        stack = stack.child(picker);
    }
    if window.model.open_approval().is_some() {
        stack = stack
            .child(line(window, kit))
            .child(crate::approval::view(window, styles));
    } else if window.model.subagent_bar().is_some() {
        stack = stack
            .child(line(window, kit))
            .child(crate::subagent::bar_view(window, kit));
    } else {
        stack = stack.child(composer(window, kit));
    }
    col()
        .w_full()
        .px(INSET)
        .pb(INSET)
        .items_center()
        .child(stack)
}

/// The open Session's queued Prompts, stacked directly above whichever foot surface stands (the composer or a
/// standing Intervention).
fn queued_prompts(window: &Window, kit: &Kit) -> Option<El> {
    let session_id = window.model.open().reference()?.session_id;
    let queued = window.model.queued_prompts(session_id);
    if queued.is_empty() {
        return None;
    }
    let mut list = col()
        .key("queued-prompts")
        .role("list")
        .label("Queued prompts")
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    for prompt in queued {
        let mut card = row()
            .key(format!("queued-prompt-{}", prompt.id))
            .role("listitem")
            .w_full()
            .min_w(0.0)
            .px(10.0)
            .py(6.0)
            .gap(8.0)
            .center_y()
            .radius(kit.radius.md)
            .fill(kit.c.layer_02)
            .border(1.0, kit.c.border_muted)
            .child(
                text(prompt.text.to_owned())
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        if prompt.refused {
            card = card.child(
                text("Waiting for this turn to end")
                    .font(kit.ty.small)
                    .color(kit.c.text_muted),
            );
        }
        list = list.child(card);
    }
    Some(list)
}

/// The composer as it stands wherever it stands, at a Session's foot or on the Landing, as wide as it is given: the
/// composer line, then the box holding the field and, under it at its right, the button. It is one element under one
/// key wherever it stands, its field's own model holding the keys as it moves.
pub(crate) fn composer(window: &Window, kit: &Kit) -> El {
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
        .on_press(|window: &mut Window| {
            window.leave_aside();
            window.composer.focused = true;
        })
        .child(auto_grow(field, LINES.0, LINES.1))
        .child(foot);
    col()
        .key("composer-foot")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(line(window, kit))
        .child(boxed)
}

/// The composer line, which says a refusal, a dismissed Intervention's way back, and what else the model has to say
/// of the composer. It is a polite status region, standing whether or not it says anything so that what it comes to
/// say is announced.
fn line(window: &Window, kit: &Kit) -> El {
    let mut region = col()
        .key("composer-status")
        .w_full()
        .min_w(0.0)
        .gap(4.0)
        .role("status")
        .live_region(LiveRegion::Polite);
    // An interrupt armed, or held for the Session a claim asked for, says so in the model's words, whatever the button
    // stands for; otherwise the model's own line.
    let said = window
        .model
        .interrupt_armed_said(STOP_KEY, window.model.sessions_beneath_working())
        .or_else(|| window.model.interrupt_requested_said())
        .or_else(|| window.model.composer_line().map(str::to_owned));
    if let Some(said) = said {
        region = region.child(
            text(said)
                .key("composer-line")
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .wrap(),
        );
    }
    let pending_approvals = if window.model.open_approval().is_none() {
        window.model.pending_approval_count()
    } else {
        0
    };
    if pending_approvals > 0 {
        let prompt = way_back_text(pending_approvals, window.platform);
        let label = way_back_label(pending_approvals, window.platform);
        let way_back = kit
            .interactive(
                row()
                    .w_full()
                    .min_w(0.0)
                    .px(6.0)
                    .py(4.0)
                    .gap(6.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .child(crate::icons::glyph(
                        shaman_icons::activity::APPROVAL,
                        12.0,
                        theme::role(kit, shaman_client_model::status::StatusRole::Warning),
                    ))
                    .child(
                        text(prompt)
                            .font(kit.ty.small_medium)
                            .color(kit.c.text_base)
                            .wrap()
                            .min_w(0.0),
                    ),
            )
            .key(APPROVAL_WAY_BACK_KEY)
            .role("button")
            .label(label)
            .on_press(|window: &mut Window| {
                window.open_or_cycle_intervention();
            });
        region = region.child(way_back);
    }
    region
}

/// The one button, as the model reads it: Stop with nothing typed where there is something to interrupt, reading
/// "esc again" once Esc has armed it, the Provisional Session on its way among them; "Try again" with nothing typed
/// where the Session the Landing's Prompt asked for was refused; otherwise what Return does, Steer where a Turn is at
/// work and Send where none is, disabled where the model would send nothing, as while the Session in view is on its way
/// or failed to open. A press leaves the keys where they were.
fn button(window: &Window, kit: &Kit) -> El {
    let reading = window
        .model
        .composer_button(window.model.sessions_beneath_working());
    let button = match reading.act {
        ComposerAct::Stop { armed } => {
            let keys = if armed { STOP_ARMED } else { STOP_KEY }.to_owned();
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
        ComposerAct::Steer => Button::new(STEER)
            .variant(ButtonVariant::Contrast)
            .on_press(|window: &mut Window| window.submit(PromptDelivery::Steer)),
        ComposerAct::Send => Button::new(SEND)
            .variant(ButtonVariant::Contrast)
            .on_press(|window: &mut Window| window.submit(PromptDelivery::Steer)),
        // The interrupt is held for the Session a claim asked for: Stop, saying so in the model's words, with nothing
        // more to press.
        ComposerAct::Interrupting => {
            let said = window.model.interrupt_requested_said().unwrap_or_default();
            Button::new(STOP)
                .variant(ButtonVariant::Outline)
                .label_with(move |font, ink| {
                    row()
                        .gap(6.0)
                        .center_y()
                        .child(text(STOP).font(font).color(ink))
                        .child(
                            text(said)
                                .key("composer-button-keys")
                                .font(font)
                                .color(ink)
                                .opacity(0.6),
                        )
                })
        }
        ComposerAct::Retry => Button::new(crate::landing::TRY_AGAIN)
            .variant(ButtonVariant::Contrast)
            .on_press(Window::try_again),
    };
    button
        .control_size(ControlSize::Small)
        .disabled(!reading.enabled)
        .build(kit)
        .key("composer-button")
        .preserve_focus_on_press(true)
}

/// The platform's keys, as Rune resolves a chord for it.
pub(crate) fn keys_of(platform: Platform) -> KeyPlatform {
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
pub(crate) fn bare(mods: Mods) -> bool {
    !(mods.shift || mods.alt || mods.ctrl || mods.cmd || mods.logo)
}

/// The composer's key hook, which Rune runs before its editor sees a key: whether the composer took it.
pub(crate) fn key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    window.leave_aside();
    // Esc never leaves the field and never clears the draft: shuts an open
    // Subagent Picker first (E10 Esc priority #2), otherwise arms or carries
    // out an interrupt.
    if ev.key == Key::Escape {
        // Held, it arms or stops nothing more: only a press does.
        if !tx.key_repeat() {
            if window.model.subagent_picker().is_open() {
                window.close_subagent_picker();
            } else {
                window.interrupt();
            }
        }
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
    // The keys rest in the field while the reader selects in the Transcript, so with nothing selected in the field the
    // copy chord copies what is selected there, which the field would otherwise take and copy nothing of. It copies the
    // selection's text, as the Transcript's own "Copy" does: the HTML Rune writes beside it when it copies a selection
    // itself is Rune's own (`RuntimeCore::copy_html`), and an app is handed none. Rune giving a selection's HTML to an
    // app (on `TextSelection`, or a `Tx` act that copies the selection as Rune does) removes this difference.
    if collapsed
        && is(window, ev, "mod+c")
        && let Some(selected) = tx.text_selection()
    {
        let selected = selected.text().to_owned();
        window.services.clipboard.copy(tx, selected);
        return true;
    }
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
        Key::Down if bare(ev.mods) && at_end => {
            if window.recall(false) {
                return true;
            }
            if window.composer.text.is_empty() {
                return window.open_subagent_picker();
            }
            return false;
        }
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

/// An interrupt armed, as the window times its lapse on Rune's frame clock: when the model says it lapses, and the
/// frame clock's reading as the window first saw it armed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Armed {
    lapses_at: Instant,
    seen_at: f64,
}

/// What the window does at the start of every frame for the composer, at `clock`, Rune's frame clock: an interrupt
/// armed lapses as long after the window saw it armed as the model gives it, measured on that clock, when the model
/// settles the composer's mode at a moment dated at the lapse it named. So a test passes the time as the `dt` of its frames, and nothing reads
/// the wall. Answers whether anything changed.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let ComposerMode::InterruptConfirmation { armed_at, .. } = window.model.composer_mode() else {
        window.armed = None;
        return false;
    };
    let Some(lapses_at) = window.model.interrupt_lapses_at() else {
        return false;
    };
    let seen_at = match window.armed {
        Some(armed) if armed.lapses_at == lapses_at => armed.seen_at,
        _ => {
            window.armed = Some(Armed {
                lapses_at,
                seen_at: clock,
            });
            clock
        }
    };
    let stands = lapses_at.saturating_duration_since(armed_at).as_secs_f64();
    let left = seen_at + stands - clock;
    if left > 0.0 {
        tx.wake_after(Duration::from_secs_f64(left));
        return false;
    }
    window.armed = None;
    // The composer's mode alone, settled at the lapse the model named; nothing else a tick moves.
    window.model.settle_composer_mode(Moment {
        now: lapses_at,
        ..window.window_moment()
    });
    true
}

impl Window {
    /// A selection began or moved in the Transcript: it is the latest, so a selection in the field collapses where its
    /// caret stands, and the copy chord copies the Transcript's.
    pub(crate) fn transcript_selected(&mut self) {
        if self.composer.anchor != self.composer.focus {
            let caret = self.composer.focus;
            self.composer.set_caret(caret);
        }
    }

    /// Esc: the interrupt's first press arms it, where there is anything to stop, and its second carries it out.
    fn interrupt(&mut self) {
        let now = self.window_moment();
        let act = if self.model.interrupt_armed() {
            ReaderAct::ConfirmInterrupt(now)
        } else {
            ReaderAct::RequestInterrupt(now)
        };
        let applied = self.apply(ClientEvent::Reader(act));
        self.reply(owed::owed(applied));
        self.show_draft();
    }

    /// Stop, pressed: the interrupt armed where it is not, and carried out, as Esc twice would.
    fn stop(&mut self) {
        if !self.model.interrupt_armed() {
            let now = self.window_moment();
            self.apply(ClientEvent::Reader(ReaderAct::RequestInterrupt(now)));
        }
        self.interrupt();
    }

    /// Gives the keys back to the draft from an armed interrupt.
    fn disarm(&mut self) {
        if self.model.interrupt_armed() {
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
