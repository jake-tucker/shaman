//! The chords a window reaches Semantic Commands by, the one formatter that says any key in the platform's own form,
//! the shared list-navigation keys, and the window's Esc priority chain (spec E10).
//!
//! The model's command catalog declares each command's window chord beside its terminal binding
//! (`SemanticCommandDescriptor::window`), so the catalog is the one table of them: the window turns each into Rune's
//! chord and lets Rune match the keys pressed against it, as Rune matches any chord on each platform's keyboard.
//!
//! A key is resolved to a command from the surface the model names (`ClientModel::key_surface`). Commands not handled
//! on desktop (such as terminal-only commands) do nothing.

use rune::{ChordKey, ChordMod, Color, El, Key as RuneKey, KeyEvent, TextStyle, Tx, row, text};
use shaman_client_model::chord::{self, Chord, Key, Modifiers};
use shaman_client_model::client::CommandAvailability;
use shaman_client_model::commands::{OverIssues, SemanticCommandId, descriptor, window_chords};
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::DirectoryBrowserProvenance;
use shaman_client_model::entrance::{ClientEvent, ReaderAct, SemanticSessionCommand};
use shaman_client_model::keys::KeySurface;

use crate::composer::{bare, keys_of};
use crate::platform::Platform;
use crate::whole_window::ServerStanding;
use crate::window::Window;

/// Direction of a single list-navigation key step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ListStep {
    Previous,
    Next,
}

impl ListStep {
    /// Signed index delta (`-1` for previous, `+1` for next).
    pub(crate) const fn delta(self) -> isize {
        match self {
            Self::Previous => -1,
            Self::Next => 1,
        }
    }
}

/// The platform the catalog resolves a chord for.
pub(crate) fn chord_platform(platform: Platform) -> chord::Platform {
    match platform {
        Platform::Mac => chord::Platform::MacOs,
        Platform::Windows => chord::Platform::Windows,
        Platform::Linux => chord::Platform::Linux,
    }
}

/// The catalog's `chord` as Rune writes it.
pub(crate) fn rune_chord(chord: Chord) -> rune::Chord {
    let key = match chord.key {
        Key::Char(character) => ChordKey::Char(character),
        Key::Enter => ChordKey::Enter,
        Key::Esc => ChordKey::Escape,
        Key::Tab => ChordKey::Tab,
        Key::Backspace => ChordKey::Backspace,
        Key::Delete => ChordKey::Delete,
        Key::Up => ChordKey::Up,
        Key::Down => ChordKey::Down,
        Key::Left => ChordKey::Left,
        Key::Right => ChordKey::Right,
        Key::Home => ChordKey::Home,
        Key::End => ChordKey::End,
        Key::PageUp => ChordKey::PageUp,
        Key::PageDown => ChordKey::PageDown,
        Key::F(number) => ChordKey::Function(number),
    };
    [
        (Modifiers::PRIMARY, ChordMod::Primary),
        (Modifiers::CONTROL, ChordMod::Ctrl),
        (Modifiers::ALT, ChordMod::Alt),
        (Modifiers::SHIFT, ChordMod::Shift),
        (Modifiers::COMMAND, ChordMod::Super),
    ]
    .into_iter()
    .filter(|(held, _)| chord.modifiers.contains(*held))
    .fold(rune::Chord::new(key), |rune, (_, modifier)| {
        rune.with(modifier)
    })
}

/// A bare key with no modifiers (`Esc`, `Enter`, `↓`).
pub(crate) const fn bare_chord(key: Key) -> Chord {
    Chord::new(key, Modifiers::NONE)
}

/// The ONE formatter for keys and chords in the desktop app, in `platform`'s own form (`⌘B` on macOS, `Ctrl+B` on
/// Windows and Linux). Bare `Esc` is written `"Esc"` on every platform rather than the macOS glyph so buttons,
/// tooltips and dialog feet stay legible.
pub(crate) fn format_chord(platform: Platform, chord: Chord) -> String {
    if chord == bare_chord(Key::Esc) {
        return "Esc".to_owned();
    }
    rune_chord(chord).label_on(keys_of(platform))
}

/// The window chord declared in the shared catalog for `id`, formatted for `platform`, where `id` has one on
/// `platform`.
pub(crate) fn command_label(platform: Platform, id: SemanticCommandId) -> Option<String> {
    descriptor(id)
        .window?
        .on(chord_platform(platform))
        .map(|chord| format_chord(platform, chord))
}

/// Formats an icon button's tooltip with its label and platform-formatted key (`"Show aside  ⇧⌘B"`).
pub(crate) fn tooltip_with_chord(label: &str, chord: &str) -> String {
    format!("{label}  {chord}")
}

/// Builds the custom label row for a button that prints its key faintly beside its name.
pub(crate) fn button_label_with_key(
    label: impl Into<String>,
    key_hint: impl Into<String>,
) -> impl FnOnce(TextStyle, Color) -> El {
    let label = label.into();
    let key_hint = key_hint.into();
    move |font, ink| {
        row()
            .gap(6.0)
            .center_y()
            .child(text(label).font(font).color(ink))
            .child(text(key_hint).font(font).color(ink).opacity(0.6))
    }
}

/// The accelerator string passed to Rune's `SplitView::sidebar_toggle`, anchored to the catalog's
/// `SemanticCommandId::SidebarToggle` chord (`mod+b`, which Rune's `IconButton::shortcut` formats as `⌘B` on macOS
/// and `Ctrl+B` on Windows and Linux).
pub(crate) fn sidebar_toggle_shortcut_spec() -> &'static str {
    let platform = chord_platform(Platform::current());
    let chord = descriptor(SemanticCommandId::SidebarToggle)
        .window
        .and_then(|window| window.on(platform));
    match chord {
        Some(chord) if chord == Chord::primary('b').on(platform) => "mod+b",
        _ => {
            unreachable!("SidebarToggle catalog chord changed; update sidebar_toggle_shortcut_spec")
        }
    }
}

/// Whether `ev` matches `chord` on `platform`.
pub(crate) fn matches(platform: Platform, ev: &KeyEvent, chord: Chord) -> bool {
    rune_chord(chord).matches_on(ev, keys_of(platform))
}

/// Whether `ev` matches `chord` on `platform` using physical-key matching (needed for Option/Alt chords on macOS such
/// as `⌥H`, which produce composed characters in `Key::Text`).
pub(crate) fn matches_tx(platform: Platform, ev: &KeyEvent, tx: &Tx, chord: Chord) -> bool {
    rune_chord(chord).matches_tx_on(ev, tx, keys_of(platform))
}

/// Whether `ev` is a list-navigation key on `platform`: `↑` and `↓` on every platform, plus `⌃P` and `⌃N` on macOS
/// alone. Off macOS `Ctrl+N` begins a new Session and is never a list key.
pub(crate) fn list_step(platform: Platform, ev: &KeyEvent) -> Option<ListStep> {
    if bare(ev.mods) {
        match ev.key {
            RuneKey::Up => return Some(ListStep::Previous),
            RuneKey::Down => return Some(ListStep::Next),
            _ => {}
        }
    }
    if platform == Platform::Mac {
        if matches(platform, ev, Chord::new(Key::Char('p'), Modifiers::CONTROL)) {
            return Some(ListStep::Previous);
        }
        if matches(platform, ev, Chord::new(Key::Char('n'), Modifiers::CONTROL)) {
            return Some(ListStep::Next);
        }
    }
    None
}

/// Whether `ev` presses macOS's quit or close-window chord (`⌘Q` or `⌘W`, both of which quit the app). Off macOS
/// there is no quit or close chord: `Ctrl+Q` and `Ctrl+W` never quit.
pub(crate) fn is_mac_quit_or_close(platform: Platform, ev: &KeyEvent) -> bool {
    if platform != Platform::Mac {
        return false;
    }
    let quit_chord = descriptor(SemanticCommandId::ApplicationExit)
        .window
        .and_then(|window| window.on(chord::Platform::MacOs));
    quit_chord.is_some_and(|chord| matches(platform, ev, chord))
        || matches(platform, ev, Chord::primary('w'))
}

/// The command `ev` presses on `platform`, as the catalog declares its window chord, where it presses one.
pub(crate) fn pressed(platform: Platform, ev: &KeyEvent) -> Option<SemanticCommandId> {
    let keys = keys_of(platform);
    window_chords(chord_platform(platform))
        .find(|(_, chord)| rune_chord(*chord).matches_on(ev, keys))
        .map(|(id, _)| id)
}

/// Resolves a key press inside an open network map window to its semantic command
/// using platform-aware chords (`Cmd` on macOS, `Ctrl` on Windows/Linux).
///
/// Chorded map bindings (`NetworkMapBack`, `NetworkMapForward`, `NetworkMapSearch`,
/// `NetworkMapResetLayout`) are declared in the shared command catalog and matched
/// via [`pressed`]. View-local single-character shortcuts (`/`, `+`, `=`, `-`, `0`,
/// `c`, `f`, `g`, `l`) stay scoped here — following the same precedent as
/// [`list_step`] — because declaring bare characters as global `window` chords in
/// the catalog would cause [`pressed`] to hijack them app-wide.
pub(crate) fn network_map_command(platform: Platform, ev: &KeyEvent) -> Option<SemanticCommandId> {
    if let Some(
        id @ (SemanticCommandId::NetworkMapBack
        | SemanticCommandId::NetworkMapForward
        | SemanticCommandId::NetworkMapSearch
        | SemanticCommandId::NetworkMapResetLayout),
    ) = pressed(platform, ev)
    {
        return Some(id);
    }
    if matches(platform, ev, bare_chord(Key::Char('/'))) {
        return Some(SemanticCommandId::NetworkMapSearch);
    }
    if matches(platform, ev, bare_chord(Key::Char('+')))
        || matches(platform, ev, bare_chord(Key::Char('=')))
    {
        return Some(SemanticCommandId::NetworkMapZoomIn);
    }
    if matches(platform, ev, bare_chord(Key::Char('-'))) {
        return Some(SemanticCommandId::NetworkMapZoomOut);
    }
    if matches(platform, ev, bare_chord(Key::Char('0'))) {
        return Some(SemanticCommandId::NetworkMapFitAll);
    }
    if matches(platform, ev, bare_chord(Key::Char('c'))) {
        return Some(SemanticCommandId::NetworkMapCentre);
    }
    if matches(platform, ev, bare_chord(Key::Char('f'))) {
        return Some(SemanticCommandId::NetworkMapFocusSelection);
    }
    if matches(platform, ev, bare_chord(Key::Char('g'))) {
        return Some(SemanticCommandId::NetworkMapShowGraph);
    }
    if matches(platform, ev, bare_chord(Key::Char('l'))) {
        return Some(SemanticCommandId::NetworkMapShowList);
    }
    None
}

impl Window {
    /// Whether any menu stands open: the Sidebar's scopes, the machines to begin on, a Sidebar row's or an unreachable
    /// machine's, a Workspace Picker row's, the machines Usage Metrics reads, one of the Issues browser's, or a pop-up menu
    /// the window draws.
    pub(crate) fn has_open_menu(&self) -> bool {
        self.choosing_scope_or_machine()
            || self.context_menu_open()
            || self.pickers.workspace_menu.is_some()
            || self.metrics.choosing_machine
            || self.issues_menu_open()
    }

    /// Whether a menu opened over the window itself stands open: a Sidebar row's, an unreachable machine's, or a pop-up
    /// menu the window draws ([`Window::popup_open`]). The keys are its own until it shuts.
    pub(crate) fn context_menu_open(&self) -> bool {
        self.sidebar.menu.is_some() || self.sidebar.unreachable_menu.is_some() || self.popup_open()
    }

    /// App-level fallback key handler (`AppSpec::on_key`): handles macOS `⌘Q` and `⌘W` everywhere (including under
    /// dialogs, the Diff Sheet, the Restart dialog, the reconnect overlay, and whole-window states), and handles
    /// attached window chords and Esc even when no element holds Rune focus.
    pub(crate) fn handle_app_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.resolve_key(ev, tx)
    }

    /// Window-root `on_key_preview`: runs outermost-first before focused fields and stops at any modal's edge (exact
    /// reach E10 gives window chords). Resolves macOS quit/close, E10's Esc chain (steps 2–6), and every catalog
    /// window chord from the surface the model names.
    pub(crate) fn resolve_window_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        self.resolve_key(ev, tx)
    }

    /// Shared key resolver for both window preview and app-level fallback.
    fn resolve_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if is_mac_quit_or_close(self.platform, ev) {
            if !tx.key_repeat() {
                self.quit(tx);
            }
            return true;
        }
        if self.popup_open() {
            return false;
        }
        if self.handle_metrics_key(ev, tx)
            || self.handle_issues_key(ev, tx)
            || self.handle_network_map_key(ev, tx)
        {
            return true;
        }
        if matches!(self.server, ServerStanding::Attached)
            && !self.reconnect_overlay_open()
            && self.model.command_palette().is_open()
            && pressed(self.platform, ev) == Some(SemanticCommandId::CommandPaletteOpen)
        {
            if !tx.key_repeat() {
                self.dismiss_palette(tx);
            }
            return true;
        }
        if matches!(self.server, ServerStanding::Attached)
            && !self.reconnect_overlay_open()
            && !self.restart_dialog_open()
            && !self.viewer_open()
            && !self.forge_media.lightbox_open()
            && !self.visual_viewer_open()
            && !self.mermaid_viewer_open()
            && !self.has_picker_open()
            && !self.update.is_open()
            && self.settings.is_open()
            && pressed(self.platform, ev) == Some(SemanticCommandId::SettingsOpen)
        {
            if !tx.key_repeat() {
                self.close_settings(tx);
            }
            return true;
        }
        if matches!(self.server, ServerStanding::Attached)
            && !self.reconnect_overlay_open()
            && !self.restart_dialog_open()
            && !self.has_picker_open()
            && self.onboarding.is_open()
            && ev.key == RuneKey::Escape
            && ev.mods == rune::Mods::default()
        {
            if !tx.key_repeat() {
                if self.onboarding.step == crate::onboarding::OnboardingStep::Providers
                    && self.settings.providers.subview
                        == crate::settings::providers::ProvidersSubview::Registry
                {
                    let _ = self.leave_providers_subview(tx);
                } else {
                    self.onboarding_skip();
                }
            }
            return true;
        }
        if self.window_covered() || !self.model.key_surface().takes_window_chords() {
            return false;
        }
        if ev.key == RuneKey::Escape {
            return self.handle_escape(tx);
        }
        if self.model.key_surface() == KeySurface::Sidebar
            && matches(self.platform, ev, Chord::primary('d'))
        {
            if !tx.key_repeat() {
                let _ = self.delete_highlighted_sidebar_row();
            }
            return true;
        }
        // A Questionnaire holding the keys takes ⌘O / Ctrl+O (omit Question) before "Switch workspace",
        // and ⌘D / Ctrl+D (decline Questionnaire), even when its input field holds focus (spec E10).
        if self.model.key_surface() == KeySurface::Intervention
            && self.model.open_questionnaire().is_some()
        {
            if matches(self.platform, ev, Chord::primary('o')) {
                if !self.intervention_is_arming() {
                    self.omit_questionnaire_question();
                }
                return true;
            }
            if matches(self.platform, ev, Chord::primary('d')) {
                if !self.intervention_is_arming() {
                    self.decline_questionnaire();
                }
                return true;
            }
        }
        pressed(self.platform, ev).is_some_and(|id| self.run_command(id, tx))
    }

    /// Carries out E10's six-step Esc priority chain from the surface the model names (`ClientModel::key_surface`):
    /// 1. Topmost overlay (menu, dialog, Diff Sheet, viewer, settings view) — handled inside the modal itself.
    /// 2. Open completion list or Subagent Picker.
    /// 3. Return keys to the composer from the queue, Transcript, Sidebar (after clearing a search query), or Aside.
    /// 4. Dismiss a standing Intervention.
    /// 5. Leave a Subagent's Session.
    /// 6. Arm / confirm the interrupt of a working Turn.
    ///
    /// Never clears a draft, never leaves the composer's field, never dismisses a Notice, and never repeats when held.
    pub(crate) fn handle_escape(&mut self, tx: &mut Tx) -> bool {
        if tx.key_repeat() {
            return true;
        }
        let surface = self.model.key_surface();
        let composer_mounted =
            !self.model.has_open_intervention() && self.model.subagent_bar().is_none();
        if !surface.is_modal() && composer_mounted && self.composer_completion.is_visible() {
            self.dismiss_completion();
            return true;
        }
        if !surface.is_modal() && self.visuals.has_interactive_focus() {
            return self.run_command(SemanticCommandId::VisualFocusRelease, tx);
        }
        match surface {
            KeySurface::CommandPalette
            | KeySurface::ModelPicker
            | KeySurface::DirectoryBrowser
            | KeySurface::WorktreePicker
            | KeySurface::WorkspacePicker
            | KeySurface::DiffSheet => false,
            KeySurface::SubagentPicker => {
                self.close_subagent_picker();
                self.focus_main_foot(tx);
                true
            }
            KeySurface::QueuedPrompts => {
                self.queue.focused = false;
                self.apply_and_reply(ClientEvent::Reader(ReaderAct::CloseComposerMode));
                self.focus_main_foot(tx);
                true
            }
            KeySurface::Transcript => {
                self.transcript_focus.clear();
                self.focus_main_foot(tx);
                true
            }
            KeySurface::Sidebar => {
                if !self.sidebar.search.text.is_empty() {
                    self.sidebar.search.text.clear();
                    self.sidebar.search.set_caret(0);
                    self.sidebar.search.focused = true;
                    self.seed_sidebar_highlight();
                } else {
                    self.panes.sidebar.end_peek();
                    self.sidebar.search.focused = false;
                    self.focus_main_foot(tx);
                }
                true
            }
            KeySurface::Aside => {
                self.focus_main_foot(tx);
                true
            }
            KeySurface::NoticeStrip => true,
            KeySurface::Intervention => {
                self.dismiss_intervention();
                self.focus_main_foot(tx);
                true
            }
            KeySurface::SubagentBar => {
                self.leave_subagent();
                self.focus_main_foot(tx);
                true
            }
            KeySurface::Composer => {
                self.interrupt();
                true
            }
        }
    }

    /// Carries out the command `id`, which a chord, button, or palette row invoked: answers whether the window carries
    /// it out. Any listed command that cannot act as things stand is refused with the availability function's sentence
    /// on the composer line (spec E11). Commands with no desktop action (or whose precondition did not hold) do nothing
    /// and return `false`.
    pub(crate) fn run_command(&mut self, id: SemanticCommandId, tx: &mut Tx) -> bool {
        if self.refuse_command_if_unreachable(id) {
            return true;
        }
        let ctx = self.availability_context();
        if let CommandAvailability::Unavailable(reason) = self.model.command_availability(id, &ctx)
        {
            self.model.say(reason);
            return true;
        }
        // What acts on the Sessions is not done beneath the Issues browser, where its reader could not see it.
        if self.issues_open() && descriptor(id).over_issues == OverIssues::Leaves {
            self.close_issues_quietly();
        }
        match id {
            SemanticCommandId::IssuesToggle => {
                self.toggle_issues(tx);
                true
            }
            SemanticCommandId::NetworkMapToggle => {
                if self.network_map_open() {
                    self.close_network_map(tx);
                } else {
                    self.open_network_map(tx);
                }
                true
            }
            SemanticCommandId::NetworkMapBack => {
                if self.network_map_open()
                    && !self.network_map_text_input_focused(&crate::network_map::MapTarget::InPlace)
                {
                    self.network_map_step_back(&crate::network_map::MapTarget::InPlace, tx);
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::NetworkMapForward => {
                if self.network_map_open()
                    && !self.network_map_text_input_focused(&crate::network_map::MapTarget::InPlace)
                {
                    self.network_map_step_forward(&crate::network_map::MapTarget::InPlace, tx);
                    true
                } else {
                    false
                }
            }
            id @ (SemanticCommandId::NetworkMapSearch
            | SemanticCommandId::NetworkMapZoomIn
            | SemanticCommandId::NetworkMapZoomOut
            | SemanticCommandId::NetworkMapFitAll
            | SemanticCommandId::NetworkMapResetLayout
            | SemanticCommandId::NetworkMapCentre
            | SemanticCommandId::NetworkMapFocusSelection
            | SemanticCommandId::NetworkMapShowGraph
            | SemanticCommandId::NetworkMapShowList) => {
                if self.network_map_open()
                    && !self.network_map_text_input_focused(&crate::network_map::MapTarget::InPlace)
                {
                    self.run_network_map_command(&crate::network_map::MapTarget::InPlace, id, tx)
                } else {
                    false
                }
            }
            SemanticCommandId::LandingIssueDetach => {
                self.model.landing_mut().detach_issues();
                true
            }
            SemanticCommandId::LandingPullRequestDetach => {
                self.model.landing_mut().detach_pull_request();
                true
            }
            SemanticCommandId::LinksToggle => {
                self.toggle_links(tx);
                true
            }
            SemanticCommandId::LinkAdd => {
                self.open_link_form();
                true
            }
            SemanticCommandId::WatchesOpen => {
                self.open_watches();
                true
            }
            SemanticCommandId::Watch => self.watch_from_command(None),
            SemanticCommandId::PullRequestUnwatch => self.unwatch_pull_request(),
            SemanticCommandId::GitActionsToggle
            | SemanticCommandId::GitCommit
            | SemanticCommandId::GitPush
            | SemanticCommandId::GitPullRequest
            | SemanticCommandId::GitCommitPush
            | SemanticCommandId::GitCommitPushPullRequest => {
                self.toggle_git_actions(shaman_client_model::pull_request_work::action_of(id), tx);
                true
            }
            SemanticCommandId::PullRequestCheckout => {
                self.open_pull_request_checkout(None);
                true
            }
            SemanticCommandId::CommandPaletteOpen => {
                if !tx.key_repeat() {
                    self.toggle_palette(tx);
                }
                true
            }
            SemanticCommandId::SidebarToggle => {
                self.toggle_sidebar(tx);
                true
            }
            SemanticCommandId::AsideToggle => {
                self.toggle_aside(tx);
                true
            }
            SemanticCommandId::MetricsShow => {
                self.open_metrics();
                true
            }
            SemanticCommandId::MetricsRefresh => {
                if self.metrics.is_open() {
                    self.refresh_metrics();
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::MetricsMachineNext => {
                let open = self.metrics.is_open();
                if open {
                    self.choose_next_metrics_machine();
                }
                open
            }
            SemanticCommandId::MetricsClose => {
                if self.metrics.is_open() {
                    self.close_metrics(tx);
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::SidebarScopeChoose => {
                self.choose_sidebar_scope(tx);
                true
            }
            SemanticCommandId::SessionNew => {
                self.panes.sidebar.end_peek();
                self.new_session();
                self.focus_main_foot(tx);
                true
            }
            SemanticCommandId::SessionList => {
                self.switch_session(tx);
                true
            }
            SemanticCommandId::SessionSettle => {
                if let Some(session) = self.model.open().reference().cloned() {
                    let settled = !self.model.open_session_is_settled();
                    self.settle_session(session, settled);
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::SessionUnsettle => {
                if let Some(session) = self.model.open().reference().cloned() {
                    self.settle_session(session, false);
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::SessionRename => self.open_rename_dialog_for_open_session(None),
            SemanticCommandId::SessionMove => self.invoke_session_move(None),
            SemanticCommandId::SessionDelete => self.open_delete_dialog_for_open_session(),
            SemanticCommandId::SessionContext => self.open_context_dialog(),
            SemanticCommandId::TranscriptFocus => self.focus_transcript(tx),
            SemanticCommandId::SessionCompact
            | SemanticCommandId::TranscriptFoldsToggle
            | SemanticCommandId::TranscriptGroupsToggle => {
                self.apply_and_reply(ClientEvent::Reader(ReaderAct::Command(
                    SemanticSessionCommand::on_view(id),
                )));
                true
            }
            SemanticCommandId::ApprovalOpen => self.open_or_cycle_intervention(),
            SemanticCommandId::QuestionnaireOpen => {
                let id = self
                    .model
                    .pending_questionnaires()
                    .into_iter()
                    .find_map(|activity| match activity {
                        shaman_protocol::Activity::Questionnaire { questionnaire, .. } => {
                            Some(questionnaire.id)
                        }
                        _ => None,
                    });
                if let Some(id) = id {
                    self.open_specific_questionnaire(id);
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::SubagentBrowse => {
                if self.open_subagent_picker() {
                    tx.focus_when_shown(crate::subagent::SUBAGENT_PICKER_KEY, false);
                    true
                } else {
                    false
                }
            }
            SemanticCommandId::WorkspaceList => {
                self.open_workspace_picker();
                true
            }
            SemanticCommandId::WorkspaceBrowse => {
                self.open_directory_browser(DirectoryBrowserProvenance::Standalone(
                    DestinationPurpose::Landing(shaman_client_model::landing::LandedBy::Choice),
                ));
                true
            }
            SemanticCommandId::WorktreeList => {
                self.open_worktree_picker();
                true
            }
            SemanticCommandId::ModelList
            | SemanticCommandId::ModelOptions
            | SemanticCommandId::ApprovalPostureOpen => {
                self.open_model_picker();
                true
            }
            SemanticCommandId::ModelOptionReasoningCycle => {
                self.cycle_reasoning_effort();
                true
            }
            SemanticCommandId::ApprovalPostureCycle => {
                self.cycle_approval_posture();
                true
            }
            SemanticCommandId::SessionSidekick => {
                self.open_sidekick();
                true
            }
            SemanticCommandId::QueuedPromptsOpen => {
                self.open_queued_prompts();
                true
            }
            SemanticCommandId::ComposerPasteExpand => self.expand_paste_command(),
            SemanticCommandId::RemoteRetry => {
                self.retry_unreachable_in_view(tx);
                true
            }
            SemanticCommandId::ConnectPasteSelected
                if self.model.discovery.selected().is_some()
                    && matches!(
                        self.model.invite_review(),
                        Some(
                            shaman_client_model::invite::Review::Entry
                                | shaman_client_model::invite::Review::Error(_)
                        )
                    ) =>
            {
                self.invite_action(id, 0, tx);
                true
            }
            SemanticCommandId::RelayCopyAddress
            | SemanticCommandId::RelayCopyCode
            | SemanticCommandId::RelayOpenBrowser => self.relay_instruction(id, tx),
            SemanticCommandId::ServeOpen
            | SemanticCommandId::InviteComputer
            | SemanticCommandId::ServeInvitePhone => self.open_serving(id, tx),
            SemanticCommandId::PairOpen => {
                self.pair_with_machine(tx);
                true
            }
            SemanticCommandId::ConnectOpen => {
                self.choose_where_to_begin(tx);
                true
            }
            SemanticCommandId::RemoteAccessOpen | SemanticCommandId::PeersOpen => {
                use shaman_client_model::access::AccessTarget;
                let target = if id == SemanticCommandId::PeersOpen {
                    AccessTarget::Inbound
                } else {
                    AccessTarget::Machines
                };
                self.open_remote_access(
                    target,
                    crate::settings::AccessOpener::Surface(self.model.key_surface()),
                    tx,
                )
            }
            SemanticCommandId::SettingsOpen => {
                if !tx.key_repeat() {
                    self.open_settings(tx);
                }
                true
            }
            SemanticCommandId::SettingsIntegrationsOpen => {
                if !tx.key_repeat() {
                    self.open_integrations_settings(tx);
                }
                true
            }
            SemanticCommandId::OnboardingOpen => {
                if !tx.key_repeat() {
                    self.open_onboarding_requested(tx);
                }
                true
            }
            SemanticCommandId::ServerRestart => {
                self.open_restart_dialog();
                true
            }
            SemanticCommandId::UpdateOpen | SemanticCommandId::UpdateCheck => {
                self.run_update_command(id)
            }
            SemanticCommandId::RelayOpen => {
                self.open_relays(tx);
                true
            }
            SemanticCommandId::WslOpen => {
                if !tx.key_repeat() {
                    self.open_wsl_dialog(tx)
                } else {
                    false
                }
            }
            SemanticCommandId::DiagramSourceToggle
            | SemanticCommandId::DiagramCopySource
            | SemanticCommandId::DiagramCopyImage
            | SemanticCommandId::DiagramSaveSvg
            | SemanticCommandId::DiagramSavePng
            | SemanticCommandId::DiagramViewerZoomIn
            | SemanticCommandId::DiagramViewerZoomOut
            | SemanticCommandId::DiagramViewerFit
            | SemanticCommandId::DiagramViewerReset
            | SemanticCommandId::DiagramViewerClose => {
                self.dispatch_active_mermaid_viewer_command(id, tx)
            }
            SemanticCommandId::VisualOpen => self.run_visual_open_command(tx),
            SemanticCommandId::VisualActivate => self.run_visual_activate_command(),
            SemanticCommandId::VisualRestart => self.run_visual_restart_command(),
            SemanticCommandId::VisualFocus => self.run_visual_focus_command(tx),
            SemanticCommandId::VisualFocusRelease => self.run_visual_focus_release_command(tx),
            SemanticCommandId::VisualCopyDescription => {
                self.run_visual_copy_description_command(tx)
            }
            SemanticCommandId::VisualViewerClose => self.run_visual_viewer_close_command(tx),
            SemanticCommandId::VisualSaveHtml => self.run_visual_save_html_command(tx),
            SemanticCommandId::VisualViewSource => self.run_visual_view_source_command(),
            SemanticCommandId::VisualCopySource => self.run_visual_copy_source_command(tx),
            SemanticCommandId::VisualCopyImage => self.run_visual_copy_image_command(tx),
            SemanticCommandId::VisualSavePng => self.run_visual_save_png_command(tx),
            SemanticCommandId::ApplicationExit => {
                self.quit(tx);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests;
