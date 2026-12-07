//! Desktop onboarding flow: a full-window split guide over this machine's own Server covering
//! **Providers**, **Derivation**, and **Workspace roots** (the three TUI onboarding steps minus
//! the terminal-only Nerd Font Icons check, since the desktop app bundles Symbols Nerd Font).
//!
//! Automatically offered when attaching to a local Server that has not been onboarded yet,
//! withdrawn if that Server is onboarded elsewhere while offered, and reopened on request via
//! `/onboarding` or the Command Palette. Finishing or skipping asks the Server to mark itself
//! onboarded (`PUT /v1/onboarded`).

pub(crate) mod derivation;
pub(crate) mod providers;
pub(crate) mod roots;
#[cfg(test)]
mod tests;

use rune::{Cursor, El, ScrollSpec, TextEdit, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_protocol::{DerivationErrand, EffectiveSettings, ProviderId};

use crate::platform::Controls;
use crate::run::Ask;
use crate::run::own::{OwnRequest, ProviderFailure};
use crate::window::{BAND, Window};

/// Width of the left vertical step rail, in points.
const RAIL_WIDTH: f32 = 290.0;

/// Element keys for the onboarding surface.
pub(crate) const ROOT_KEY: &str = "onboarding-root";
pub(crate) const BAND_KEY: &str = "onboarding-band";
pub(crate) const RAIL_KEY: &str = "onboarding-rail";
pub(crate) const SKIP_KEY: &str = "onboarding-skip";
pub(crate) const CANVAS_KEY: &str = "onboarding-canvas";
pub(crate) const STEP_TITLE_KEY: &str = "onboarding-step-title";
pub(crate) const BACK_KEY: &str = "onboarding-back";
pub(crate) const NEXT_KEY: &str = "onboarding-next";
pub(crate) const LOCK_NOTE_KEY: &str = "onboarding-lock-note";
pub(crate) const RECHECK_KEY: &str = "onboarding-recheck";
pub(crate) const BROWSE_REGISTRY_KEY: &str = "onboarding-browse-registry";
pub(crate) const REGISTRY_BACK_KEY: &str = "onboarding-registry-back";
pub(crate) const WSL_ESCAPE_KEY: &str = "onboarding-wsl-escape";

/// Element key for a rail step row (`1`, `2`, or `3`).
pub(crate) fn rail_step_key(step: OnboardingStep) -> String {
    format!("onboarding-rail-step-{}", step.number())
}

/// Element key for a provider card on Step 1.
pub(crate) fn provider_card_key(provider: &ProviderId) -> String {
    format!("onboarding-provider-card-{provider}")
}

/// Element key for a provider card's status label on Step 1.
pub(crate) fn provider_status_key(provider: &ProviderId) -> String {
    format!("onboarding-provider-status-{provider}")
}

/// Element key for a provider card's unavailable fix hint on Step 1.
pub(crate) fn provider_fix_key(provider: &ProviderId) -> String {
    format!("onboarding-provider-fix-{provider}")
}

/// How onboarding came to be open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OnboardingOpening {
    /// Offered automatically because the local Server reported `onboarded == false`.
    Offered,
    /// Opened explicitly by the reader via `/onboarding` or the Command Palette.
    Requested,
}

/// The three steps of the desktop onboarding flow.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum OnboardingStep {
    #[default]
    Providers,
    Derivation,
    WorkspaceRoots,
}

impl OnboardingStep {
    pub(crate) const ALL: [Self; 3] = [Self::Providers, Self::Derivation, Self::WorkspaceRoots];

    pub(crate) const fn number(self) -> usize {
        match self {
            Self::Providers => 1,
            Self::Derivation => 2,
            Self::WorkspaceRoots => 3,
        }
    }

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Providers => "Providers",
            Self::Derivation => "Derivation",
            Self::WorkspaceRoots => "Workspace roots",
        }
    }

    pub(crate) const fn subtitle(self) -> &'static str {
        match self {
            Self::Providers => "Choose which providers Shaman can use. Enable at least one.",
            Self::Derivation => {
                "Choose which model derives titles, icons, and branch names. Pick something cheap."
            }
            Self::WorkspaceRoots => {
                "Directories your work lives in. Shaman lists repositories inside each root under workspaces."
            }
        }
    }

    pub(crate) const fn prev(self) -> Option<Self> {
        match self {
            Self::Providers => None,
            Self::Derivation => Some(Self::Providers),
            Self::WorkspaceRoots => Some(Self::Derivation),
        }
    }
}

/// What the desktop window holds of the onboarding flow.
#[derive(Clone, Debug, Default)]
pub(crate) struct OnboardingView {
    pub(crate) opening: Option<OnboardingOpening>,
    pub(crate) step: OnboardingStep,
    pub(crate) dismissed_this_connection: bool,
    pub(crate) next_request_id: u64,
    pub(crate) marking_onboarded: Option<u64>,
    /// Selected derivation value on Step 2 (follows Server Settings until the reader edits it).
    pub(crate) derivation: DerivationErrand,
    pub(crate) derivation_follows: bool,
    pub(crate) derivation_saving: Option<u64>,
    pub(crate) derivation_error: Option<String>,
    /// Draft workspace roots on Step 3 (follows Server Settings until the reader edits it).
    pub(crate) roots_draft: Vec<String>,
    pub(crate) roots_follows: bool,
    pub(crate) roots_input: TextEdit,
    pub(crate) roots_input_error: Option<String>,
    pub(crate) roots_saving: Option<u64>,
    pub(crate) roots_error: Option<String>,
}

impl OnboardingView {
    pub(crate) fn is_open(&self) -> bool {
        self.opening.is_some()
    }

    pub(crate) fn is_saving(&self) -> bool {
        self.derivation_saving.is_some() || self.roots_saving.is_some()
    }

    pub(crate) fn reset_for_connection(&mut self) {
        self.dismissed_this_connection = false;
        self.marking_onboarded = None;
        self.derivation_saving = None;
        self.roots_saving = None;
    }

    pub(crate) fn take_request_id(&mut self) -> u64 {
        self.next_request_id = self.next_request_id.wrapping_add(1).max(1);
        self.next_request_id
    }

    pub(crate) fn open_fresh(&mut self, opening: OnboardingOpening, settings: &EffectiveSettings) {
        self.opening = Some(opening);
        self.step = OnboardingStep::Providers;
        self.derivation = settings.derivation.errand.clone();
        self.derivation_follows = true;
        self.derivation_saving = None;
        self.derivation_error = None;
        self.roots_draft = settings.workspace.roots.clone();
        self.roots_follows = true;
        self.roots_input = TextEdit::new("");
        self.roots_input_error = None;
        self.roots_saving = None;
        self.roots_error = None;
    }

    pub(crate) fn close(&mut self) {
        self.opening = None;
        self.derivation_saving = None;
        self.derivation_error = None;
        self.roots_saving = None;
        self.roots_error = None;
        self.roots_input_error = None;
    }

    pub(crate) fn adopt_settings(&mut self, settings: &EffectiveSettings) {
        if !self.is_open() {
            return;
        }
        if self.derivation_follows {
            self.derivation = settings.derivation.errand.clone();
        }
        if self.roots_follows {
            self.roots_draft = settings.workspace.roots.clone();
        }
    }
}

/// Provider glyph shared across Step 1 (Providers) and Step 2 (Derivation).
pub(crate) fn provider_glyph(
    provider: &ProviderId,
    kind: Option<shaman_protocol::ProviderKind>,
) -> char {
    if kind == Some(shaman_protocol::ProviderKind::Native) || provider.is_native() {
        shaman_icons::provider_glyph_for(provider, Some(shaman_protocol::ProviderKind::Native))
            .unwrap_or(shaman_icons::ACP_PROVIDER)
    } else {
        shaman_icons::ACP_PROVIDER
    }
}

/// Shared inline status/error banner across onboarding steps.
pub(crate) fn notice_banner(message: String, danger: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let (bg, border, fg) = if danger {
        (c.danger.bg, c.danger.border, c.danger.fg)
    } else {
        (c.info.bg, c.info.border, c.info.fg)
    };
    row()
        .w_full()
        .px(12.0)
        .py(8.0)
        .radius(8.0)
        .fill(bg)
        .border(1.0, border)
        .child(text(message).font(kit.ty.small).color(fg).wrap())
}

/// Renders the onboarding flow across the full attached window (Variant B: Split guide).
pub(crate) fn view(window: &Window, kit: &Kit, controls: Controls) -> El {
    let c = &kit.c;

    let band = row()
        .key(BAND_KEY)
        .w_full()
        .h(BAND)
        .items_center()
        .pl(controls.leading + 12.0)
        .pr(controls.trailing + 12.0)
        .fill(c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_base)
        .child(text("Shaman").font(kit.ty.ui_medium).color(c.text_base))
        .window_drag();

    let body = row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(left_rail(window, kit))
        .child(right_canvas(window, kit));

    col()
        .key(ROOT_KEY)
        .w_full()
        .h_full()
        .fill(c.bg_base)
        .child(band)
        .child(body)
}

fn left_rail(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let heading_style = TextStyle {
        size: 18.0,
        ..kit.ty.ui_medium
    };
    let providers_ready = providers::can_continue(window);

    let mut steps_col = col().w_full().gap(6.0);
    for step in OnboardingStep::ALL {
        let active = step == window.onboarding.step;
        let summary = match step {
            OnboardingStep::Providers => providers::summary(window),
            OnboardingStep::Derivation => derivation::summary(window),
            OnboardingStep::WorkspaceRoots => roots::summary(window),
        };
        let done = match step {
            OnboardingStep::Providers => providers_ready && !active,
            OnboardingStep::Derivation => window.onboarding.step == OnboardingStep::WorkspaceRoots,
            OnboardingStep::WorkspaceRoots => !window.onboarding.roots_draft.is_empty(),
        };
        let locked = step != OnboardingStep::Providers && !providers_ready;

        let indicator = el()
            .size(22.0, 22.0)
            .radius(11.0)
            .center()
            .fill(if active {
                c.bg_contrast
            } else if done {
                c.success.bg
            } else {
                c.layer_02
            })
            .border(
                1.0,
                if active {
                    c.bg_contrast
                } else if done {
                    c.success.border
                } else {
                    c.border_base
                },
            )
            .child(if done && !active {
                icon(kit.glyph.check_small, 12.0).color(c.success.fg)
            } else {
                text(step.number().to_string())
                    .font(kit.ty.small_medium)
                    .color(if active {
                        c.text_contrast
                    } else {
                        c.text_muted
                    })
            });

        let mut step_row = row()
            .key(rail_step_key(step))
            .role("button")
            .label(step.title())
            .disabled(locked || window.onboarding.is_saving())
            .cursor(if locked {
                Cursor::Default
            } else {
                Cursor::Pointer
            })
            .w_full()
            .padding(10.0)
            .gap(10.0)
            .radius(8.0)
            .fill(if active { c.bg_base } else { c.layer_01 })
            .border(1.0, if active { c.border_strong } else { c.layer_01 })
            .child(indicator)
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(text(step.title()).font(kit.ty.ui_medium).color(if active {
                        c.text_base
                    } else if locked {
                        c.text_faint
                    } else {
                        c.text_muted
                    }))
                    .child(
                        text(summary)
                            .font(kit.ty.small)
                            .color(c.text_faint)
                            .truncate(),
                    ),
            );
        if !locked && !window.onboarding.is_saving() {
            step_row = step_row
                .hover_fill(c.hover)
                .on_press(move |w: &mut Window| w.onboarding_goto_step(step));
        }
        steps_col = steps_col.child(step_row);
    }

    let skip_label = match window.onboarding.opening {
        Some(OnboardingOpening::Requested) => "Close onboarding",
        _ => "Skip setup for now",
    };

    col()
        .key(RAIL_KEY)
        .w(RAIL_WIDTH)
        .h_full()
        .padding(24.0)
        .gap(24.0)
        .fill(c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], c.border_base)
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("Welcome to Shaman")
                        .font(heading_style)
                        .color(c.text_base),
                )
                .child(
                    text("Set up your providers, derivation model, and workspace roots.")
                        .font(kit.ty.small)
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(steps_col)
        .child(el().grow(1.0))
        .child(
            col()
                .w_full()
                .gap(8.0)
                .child(
                    row().child(
                        Button::new(skip_label)
                            .variant(ButtonVariant::Ghost)
                            .control_size(ControlSize::Small)
                            .on_press(Window::onboarding_skip)
                            .build(kit)
                            .key(SKIP_KEY),
                    ),
                )
                .child(
                    text("Revisit anytime with /onboarding.")
                        .font(kit.ty.small)
                        .color(c.text_faint)
                        .wrap(),
                ),
        )
}

fn right_canvas(window: &Window, kit: &Kit) -> El {
    let c = &kit.c;
    let step = window.onboarding.step;
    let title_style = TextStyle {
        size: 22.0,
        ..kit.ty.ui_medium
    };

    let in_registry = step == OnboardingStep::Providers
        && window.settings.providers.subview
            == crate::settings::providers::ProvidersSubview::Registry;

    let body_content = if in_registry {
        providers::registry_view(window, kit)
    } else {
        col()
            .w_full()
            .max_w(780.0)
            .px(44.0)
            .pt(36.0)
            .pb(28.0)
            .gap(22.0)
            .child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(
                        text(format!("STEP {} OF 3", step.number()))
                            .font(kit.ty.small_medium)
                            .color(c.text_faint),
                    )
                    .child(
                        text(step.title())
                            .key(STEP_TITLE_KEY)
                            .font(title_style)
                            .color(c.text_base),
                    )
                    .child(
                        text(step.subtitle())
                            .font(kit.ty.body)
                            .color(c.text_muted)
                            .wrap(),
                    ),
            )
            .child(match step {
                OnboardingStep::Providers => providers::view(window, kit),
                OnboardingStep::Derivation => derivation::view(window, kit),
                OnboardingStep::WorkspaceRoots => roots::view(window, kit),
            })
    };

    let locked = step == OnboardingStep::Providers && !providers::can_continue(window);
    let saving = window.onboarding.is_saving();
    let next_label = match step {
        OnboardingStep::WorkspaceRoots => {
            if saving {
                "Saving…"
            } else {
                "Start using Shaman"
            }
        }
        _ => {
            if saving {
                "Saving…"
            } else {
                "Continue →"
            }
        }
    };

    let mut nav = row()
        .w_full()
        .px(44.0)
        .py(14.0)
        .center_y()
        .gap(12.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_base);

    if step.prev().is_some() {
        nav = nav.child(
            Button::new("← Back")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .disabled(saving)
                .on_press(Window::onboarding_prev_step)
                .build(kit)
                .key(BACK_KEY),
        );
    }

    nav = nav.child(el().grow(1.0).min_w(0.0).child(
        if let Some(reason) = providers::lock_reason(window)
            && step == OnboardingStep::Providers
        {
            text(reason)
                .key(LOCK_NOTE_KEY)
                .font(kit.ty.small)
                .color(c.warning.fg)
        } else {
            text("").font(kit.ty.small)
        },
    ));

    if !in_registry {
        nav = nav.child(
            Button::new(next_label)
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Regular)
                .disabled(locked || saving)
                .on_press(Window::onboarding_next_step)
                .build(kit)
                .key(NEXT_KEY),
        );
    }

    let scroll_area = if in_registry {
        col()
            .key("onboarding-registry-pane")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(body_content)
    } else {
        col()
            .key("onboarding-step-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(body_content)
    };

    let mut canvas = col()
        .key(CANVAS_KEY)
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .min_h(0.0)
        .child(scroll_area);
    if !in_registry {
        canvas = canvas.child(nav);
    }
    canvas
}

impl Window {
    /// Reconciles onboarding with the local Server's onboarded standing after any lifecycle event.
    pub(crate) fn sync_onboarding(&mut self) -> Vec<Ask> {
        let mut asks = Vec::new();
        match self.model.local_onboarded() {
            Some(false)
                if self.model.settings_received()
                    && !self.onboarding.is_open()
                    && !self.onboarding.dismissed_this_connection =>
            {
                let settings = self.model.settings().clone();
                self.onboarding
                    .open_fresh(OnboardingOpening::Offered, &settings);
                self.settings.providers.leave_subview();
                if let Some(ask) = self.settings.providers.begin_read() {
                    asks.push(ask);
                }
            }
            Some(true) if self.onboarding.opening == Some(OnboardingOpening::Offered) => {
                self.onboarding.close();
                self.settings.providers.leave_subview();
            }
            _ => {}
        }
        if self.model.settings_received() {
            let settings = self.model.settings().clone();
            self.onboarding.adopt_settings(&settings);
        }
        asks
    }

    /// Opens onboarding explicitly because the reader ran `/onboarding` or chose it from the palette.
    pub(crate) fn open_onboarding_requested(&mut self, tx: &mut Tx) {
        if !matches!(self.server, crate::whole_window::ServerStanding::Attached) {
            return;
        }
        self.dismiss_palette(tx);
        if self.settings.is_open() {
            self.close_settings(tx);
        }
        let picker_asks = self.close_all_pickers();
        let settings = self.model.settings().clone();
        self.onboarding
            .open_fresh(OnboardingOpening::Requested, &settings);
        self.settings.providers.leave_subview();
        let mut asks = picker_asks;
        if let Some(ask) = self.settings.providers.begin_read() {
            asks.push(ask);
        }
        self.reply(asks);
    }

    /// Skips or closes onboarding, marking the local Server onboarded if it has not been yet.
    pub(crate) fn onboarding_skip(&mut self) {
        if !self.onboarding.is_open() {
            return;
        }
        let needs_mark = self.model.local_onboarded() != Some(true);
        self.onboarding.close();
        self.onboarding.dismissed_this_connection = true;
        self.settings.providers.leave_subview();
        if needs_mark {
            self.mark_server_onboarded();
        }
    }

    /// Skips local onboarding (same as [`Self::onboarding_skip`]) and opens the Windows WSL2 setup dialog immediately
    /// (Spec #1034 Section 8.3). No-op on non-Windows platforms.
    pub(crate) fn onboarding_skip_to_wsl(&mut self, tx: &mut Tx) {
        if self.platform != crate::platform::Platform::Windows || !self.onboarding.is_open() {
            return;
        }
        self.onboarding_skip();
        let _ = self.open_wsl_dialog(tx);
    }

    /// Sends `PUT /v1/onboarded` to this machine's Server.
    pub(crate) fn mark_server_onboarded(&mut self) {
        let request_id = self.onboarding.take_request_id();
        self.onboarding.marking_onboarded = Some(request_id);
        self.reply(vec![Ask::Own(OwnRequest::MarkOnboarded { request_id })]);
    }

    pub(crate) fn onboarding_mark_answered(
        &mut self,
        request_id: u64,
        _result: Result<(), ProviderFailure>,
    ) {
        if self.onboarding.marking_onboarded == Some(request_id) {
            self.onboarding.marking_onboarded = None;
        }
    }

    pub(crate) fn onboarding_goto_step(&mut self, step: OnboardingStep) {
        if self.onboarding.is_saving() {
            return;
        }
        if step != OnboardingStep::Providers && !providers::can_continue(self) {
            return;
        }
        if self.onboarding.step == OnboardingStep::Derivation
            && step == OnboardingStep::WorkspaceRoots
            && self.onboarding.derivation != self.model.settings().derivation.errand
        {
            self.onboarding_confirm_derivation();
            return;
        }
        self.settings.providers.leave_subview();
        self.onboarding.step = step;
    }

    pub(crate) fn onboarding_prev_step(&mut self) {
        if self.onboarding.is_saving() {
            return;
        }
        if let Some(prev) = self.onboarding.step.prev() {
            self.settings.providers.leave_subview();
            self.onboarding.step = prev;
        }
    }

    pub(crate) fn onboarding_next_step(&mut self) {
        if self.onboarding.is_saving() {
            return;
        }
        match self.onboarding.step {
            OnboardingStep::Providers => {
                if !providers::can_continue(self) {
                    return;
                }
                self.settings.providers.leave_subview();
                self.onboarding.step = OnboardingStep::Derivation;
            }
            OnboardingStep::Derivation => {
                self.onboarding_confirm_derivation();
            }
            OnboardingStep::WorkspaceRoots => {
                self.onboarding_confirm_roots();
            }
        }
    }

    /// Reconciles an accepted or refused `RuntimeRequest::ApplySetting` that onboarding sent.
    pub(crate) fn onboarding_settle_setting(
        &mut self,
        request_id: u64,
        error: Option<&str>,
    ) -> bool {
        if self.onboarding.derivation_saving == Some(request_id) {
            self.onboarding.derivation_saving = None;
            match error {
                None => {
                    self.onboarding.derivation_error = None;
                    if self.onboarding.step == OnboardingStep::Derivation {
                        self.onboarding.step = OnboardingStep::WorkspaceRoots;
                    }
                }
                Some(message) => {
                    self.onboarding.derivation_error =
                        Some(format!("Could not save derivation setting: {message}"));
                }
            }
            return true;
        }
        if self.onboarding.roots_saving == Some(request_id) {
            self.onboarding.roots_saving = None;
            match error {
                None => {
                    self.onboarding.roots_error = None;
                    self.onboarding.close();
                    self.onboarding.dismissed_this_connection = true;
                    self.mark_server_onboarded();
                }
                Some(message) => {
                    self.onboarding.roots_error =
                        Some(format!("Could not save workspace roots: {message}"));
                }
            }
            return true;
        }
        false
    }
}
