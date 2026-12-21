//! The window: what it holds, how it is drawn, and the Rune app that opens it.
//!
//! Nothing a window shows is held in a static or in the process: it is all in [`Window`], Rune's state for the window,
//! the model it draws from among it.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::rc::Rc;

use rune::{App, AppSpec, Cx, El, TextEdit, Titlebar, Tx, col, row, text};
use rune_kit::shell::{SidebarPeek, SidebarToggle, SplitView, TOOLBAR_HEIGHT};

use shaman_client_model::{
    client::ClientModel,
    draft::DraftKey,
    entrance::{ClientEvent, ReaderAct},
    keys::{FocusedSurface, KeySurface},
    sidebar::SidebarListingScope,
};
use shaman_managed_client::channel::Channel;
use shaman_protocol::{SessionTimestamp, Workspace};

use crate::landing::Resolution;
use crate::layout::{self, Opening, Panes, Size};
use crate::os::{Paths, Services};
use crate::platform::{Controls, Platform};
use crate::run::Replier;
use crate::start::StartRequests;
use crate::theme::{self, Theme};
use crate::whole_window::{self, ServerStanding, Timings};
use crate::{
    aside, band, diff_sheet, icons, notice_strip, reconnect, restart, sessions, transcript,
};

/// The band's height, in points: the height of Rune's split view's bands, above the Sidebar and above the main view
/// and the Aside, which a whole-window state's band keeps too. On macOS the traffic lights are centred in it.
pub(crate) const BAND: f32 = TOOLBAR_HEIGHT;

/// How far the band's content stands from the controls' room, or from the window's edge where there are none.
const BAND_INSET: f32 = 12.0;

/// The width of the focus ring an element with none of its own draws, in points: Rune's own default ring's (AppKit's),
/// so taking the kit's in its place changes only its colour.
const FOCUS_RING_WIDTH: f32 = 3.0;

/// How far outside an element's border box that ring stands, in points: Rune's default's, just outside the box.
const FOCUS_RING_OFFSET: f32 = 0.0;

/// The most a [`Window`] may take where it stands, what it boxes aside.
const WINDOW_BYTES: usize = 20 * 1024;
const _: () = assert!(std::mem::size_of::<Window>() <= WINDOW_BYTES);

/// A scene: its name, and what it sets of the window's state.
pub(crate) type Scene = (&'static str, fn(&mut Window));

/// What a window holds: Rune's state for it.
///
/// It is moved by value as a window is made, and an unoptimized build gives every such move, and every window one
/// function holds, room of its own on the stack. So whatever of it is large is boxed, and it is kept to
/// [`WINDOW_BYTES`].
pub(crate) struct Window {
    /// The window's size as it opens.
    pub(crate) size: Size,
    /// The window's current laid-out viewport size `[width, height]` in points.
    pub(crate) viewport: [f32; 2],
    /// The window's latest laid-out width, in points, read by responsive dialogs such as the Model Picker.
    pub(crate) layout_width: f32,
    /// Debug/test scene override forcing the Model Picker's narrow single-column layout at default snapshot size.
    #[cfg(any(debug_assertions, test))]
    pub(crate) narrow_picker_preview: bool,
    /// The platform whose window the view lays out.
    pub(crate) platform: Platform,
    pub(crate) local_machine: String,
    /// The Sidebar and the Aside: both widths, which of them show, and which the window closed for want of room.
    pub(crate) panes: Panes,
    /// The form the window opened pinned to paint in until its Server's Settings arrive, or none, where it paints in the
    /// OS's ([`Window::pinned`]).
    pub(crate) opened_pinned: Option<theme::Form>,
    /// The Channel the window serves.
    pub(crate) channel: Channel,
    /// Where the window stands with its Server.
    pub(crate) server: ServerStanding,
    /// The button the keys were last handed to as a whole-window state came to stand, so each is handed them once.
    pub(crate) keys_held_by: Option<&'static str>,
    /// Where the window asks the process's start for a start.
    pub(crate) start: StartRequests,
    /// The OS's services, as the window's handlers reach them.
    pub(crate) services: Services,
    /// How long the window waits on what it waits on.
    pub(crate) timings: Timings,
    /// Whether this is a development build, whose failures name the script that builds the app with its `shaman`.
    pub(crate) development: bool,
    /// The theme the window is drawn in.
    pub(crate) theme: Theme,
    /// The model the window draws from, which every event its Server says lands in: its Settings, the Sessions it
    /// lists, the Session open and the draft the composer sends.
    pub(crate) model: Box<ClientModel>,
    /// The one route every reply the model makes takes back to the run, while one runs.
    pub(crate) replier: Option<Replier>,
    /// The composer's text as the reader edits it, with its caret and selection, which are the window's own: the
    /// model holds the draft, each edit handed to it as it is made.
    pub(crate) composer: TextEdit,
    /// Whose draft the composer shows: the Session in view as the composer last showed or handed over its draft.
    pub(crate) composing: Option<DraftKey>,
    /// Slash Command and Skill completion list state for the composer.
    pub(crate) composer_completion: crate::composer::ComposerCompletion,
    /// Maps inline Rune `Mark::Pill` IDs in the composer to their Skill Invocation, Attachment, and Collapsed Paste
    /// metadata for undo, copy/cut, tray rendering, and editor sync.
    pub(crate) composer_pills: crate::composer::ComposerPills,
    /// Pending Attachment uploads, recalled Attachment storage checks, and main-view drop veil state.
    pub(crate) composer_attachments: crate::composer::ComposerAttachments,
    /// Loaded Skill Catalog for the active Outlook and `(provider, execution_directory)` request.
    pub(crate) skill_catalog: crate::composer::SkillCatalogState,
    /// Top Y coordinate of `composer-box` in window points from its latest layout pass, used to clamp the completion
    /// list's height in short windows.
    pub(crate) composer_box_top: f32,
    /// An interrupt armed, as the window times its lapse on the frame clock.
    pub(crate) armed: Option<crate::composer::Armed>,
    /// Hover and focus state for the open Session's queued Prompt cards.
    pub(crate) queue: crate::composer::QueueView,
    /// A self-presented Intervention's arming guard, timed on the frame clock.
    pub(crate) intervention_arming: Option<crate::approval::InterventionArming>,
    /// The Intervention (and Question index) that last held focus, so focus moves cleanly into the panel and back.
    pub(crate) intervention_focused: Option<crate::approval::FocusedIntervention>,
    /// The freeform text editor for the currently shown Question, mirrored from the model's staged draft.
    pub(crate) questionnaire_input: TextEdit,
    /// Which Session, Questionnaire, and Question index `questionnaire_input` currently represents.
    pub(crate) questionnaire_input_for: Option<(
        shaman_protocol::SessionReference,
        shaman_protocol::QuestionnaireId,
        usize,
    )>,
    /// What the window holds of its Sidebar beside what the model lists: its search, its shelf, its card and menu.
    pub(crate) sidebar: sessions::Sidebar,
    /// Whether the keys were last put on the line standing in the composer's place, to come back to it.
    pub(crate) keys_on_access_bar: bool,
    /// What the window holds of its pickers beside the shared model's state: their text editors and row menu.
    pub(crate) pickers: crate::pickers::Pickers,
    /// What the window holds of the Rename, Delete, and Icon Picker dialogs.
    pub(crate) dialogs: crate::dialogs::SessionDialogs,
    /// What the window holds of the Command Palette beside the shared model's state: its search field and saved focus.
    pub(crate) palette: crate::palette::PaletteViewState,
    /// What the window holds of the desktop app's settings view: whether the sheet is open, which row holds focus, and
    /// any optimistic in-flight edits or save failures.
    pub(crate) settings: Box<crate::settings::SettingsView>,
    /// What the window holds of the desktop app's Usage Metrics view: whether it is open,
    /// active range/measure/breakdown/lens choices, cached Usage/Insights/Workspaces reports,
    /// and chart drill-down selection.
    pub(crate) metrics: crate::metrics::MetricsView,
    /// What the window holds of the Issues browser beside the shared model's state: its fields' text, its menus, and
    /// the images in view.
    pub(crate) issues: Box<crate::issues::IssuesView>,
    /// What the window holds of the desktop network map (in-place and detached windows).
    pub(crate) network_map: Box<crate::network_map::NetworkMapHost>,
    /// What the window holds of the work on pull requests beside the shared model's state: its fields' text, the band's
    /// menu, and the plan of a git action on the screen.
    pub(crate) pr: Box<crate::pr::PrView>,
    /// What the window holds of the desktop onboarding flow: whether it is open, which step is on show, and its drafts.
    pub(crate) onboarding: crate::onboarding::OnboardingView,
    /// Whether the window's title has been set to name its Channel. A workaround: Rune's `AppSpec::title` is a
    /// `&'static str`, so a title made at launch is set on the first poll instead; a title Rune took as a `String` as
    /// the app is built would remove this and the poll's step.
    pub(crate) titled: bool,
    /// The window's asking its Server where its Landing stands, which the model holds.
    pub(crate) resolution: Resolution,
    /// The wall clock the open Session's own moments are read against: how long the work its Working Indicator
    /// stands for has been under way.
    pub(crate) exchange_epoch: std::time::Instant,
    pub(crate) session_clock: SessionClock,
    /// How long the Working Indicator last said its work had been under way, so the window is drawn again as that
    /// moves and not otherwise.
    pub(crate) counted: Option<String>,
    /// Where the Transcript offers Latest and how much room its line has.
    pub(crate) transcript_foot: transcript::foot::Foot,
    /// Roving keyboard focus memory for the open Session's Transcript (spec E16).
    pub(crate) transcript_focus: transcript::TranscriptFocus,
    /// Transient "Copied" confirmation state for Markdown code and quote copy buttons.
    pub(crate) markdown_copy: crate::markdown_copy::MarkdownCopyState,
    /// Rune diff states for open inline File Changes and the Diff Sheet modal.
    pub(crate) diffs: Box<diff_sheet::DiffViews>,
    /// In-memory picture byte cache, Rune decoded images, in-flight fetches, and full-window viewer state.
    pub(crate) pictures: crate::pictures::PictureStore,
    /// The images issues and pull requests show, fetched through their Servers, and the lightbox over them.
    pub(crate) forge_media: crate::forge_media::ForgeMediaStore,
    /// On-demand still previews and full-window viewer for published session visuals (`#1223`).
    pub(crate) visuals: crate::visuals::VisualStore,
    /// Per-diagram Mermaid source toggle state for rendered Markdown surfaces.
    pub(crate) mermaid: crate::mermaid::MermaidState,
    /// The notice strip standing across the top of the main view beneath the band.
    pub(crate) notices: notice_strip::NoticeStrip,
    /// Monotonic counter giving each shell-environment shortfall notice a fresh identity across starts.
    pub(crate) shell_env_notices: u64,
    /// Where this Channel's `server.log` lives, once the run reports it.
    pub(crate) server_log: Option<PathBuf>,
    /// Whether the keyboard currently rests in the Aside's unified list.
    pub(crate) aside_focused: bool,
    /// What the window holds of its Aside's live-duration ticking beside the model.
    pub(crate) aside_state: aside::AsideState,
    /// Per-session cache and held snapshot for the band's header and trailing pills.
    pub(crate) band_state: band::BandState,
    /// Focus tracking for the Subagent Picker and Subagent bar.
    pub(crate) subagent_focus: crate::subagent::SubagentFocus,
    /// What the window holds of an in-flight Restart: the confirmation dialog, the immediate "Restarting Shaman…"
    /// overlay, and any post-stop failure.
    pub(crate) restart: restart::RestartState,
    /// What the window holds of the software update beside the model: which of its surfaces stands, where the band's
    /// pill was laid out, and whether Shaman was updated under the window.
    pub(crate) update: crate::update::UpdateView,
    pub(crate) invite_opener: Option<crate::invite::Opener>,
    /// Settings temporarily covers a verified invite while fixing reverse access.
    pub(crate) offer_setup: bool,
    pub(crate) interactive_setup:
        Option<shaman_protocol::interactive_pairing::StartInteractiveLaptopRequest>,
    pub(crate) interactive: Option<shaman_client_model::interactive::Attempt>,
    /// Rune editor for the local name or private paste field.
    pub(crate) invite_field: rune::TextEdit,
    /// What the window holds of the Windows WSL2 modal dialog beside the shared model's `WslFlow`.
    pub(crate) wsl: crate::wsl::WslView,
    /// The surface Rune's focus was last synchronized to from the model's [`KeySurface`].
    pub(crate) synced_surface: Option<KeySurface>,
    /// The macOS menu bar snapshot last sent through [`Services::menu_bar`], so unchanged frames send nothing again.
    pub(crate) menu_bar: Option<Vec<crate::menu_bar::MenuEntry>>,
    /// A Notification withdrawn solely because this window regained focus (`App::on_focus(true)`) while its target
    /// Session was already open, kept briefly so a macOS click whose `windowDidBecomeKey` landed ahead of
    /// `didReceiveNotificationResponse` still closes standing sheets and pickers.
    pub(crate) withdrawn_on_focus:
        Option<(String, shaman_client_model::notifications::NotificationCall)>,
    /// Fixed-word Announcements decided by the model that are awaiting Rune's `Tx::announce` (spec E16).
    pub(crate) pending_announcements: Vec<shaman_client_model::announcements::Announcement>,
}

/// The wall clock a Session's own moments, its Server's, are read against. A test sets one of its own.
#[derive(Clone)]
pub(crate) struct SessionClock(Rc<dyn Fn() -> SessionTimestamp>);

impl SessionClock {
    /// The system's clock.
    pub(crate) fn system() -> SessionClock {
        SessionClock(Rc::new(SessionTimestamp::now))
    }

    /// A clock that reads `now`, in milliseconds since the epoch, as a test moves it.
    #[cfg(test)]
    pub(crate) fn at(now: Rc<std::cell::Cell<u64>>) -> SessionClock {
        SessionClock(Rc::new(move || SessionTimestamp(now.get())))
    }

    pub(crate) fn now(&self) -> SessionTimestamp {
        (self.0)()
    }
}

/// Bounded per-session cache plus last-rendered value held across in-flight session switches.
///
/// Used by the band, Subagent bar, and Aside Changes section so switching between sessions or
/// subagents keeps elements mounted without layout shifts and restores visited sessions on frame 0.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeldSessionCache<T> {
    session: Option<shaman_protocol::SessionReference>,
    held: Option<T>,
    cache: Vec<(shaman_protocol::SessionReference, T)>,
}

impl<T> Default for HeldSessionCache<T> {
    fn default() -> Self {
        Self {
            session: None,
            held: None,
            cache: Vec::new(),
        }
    }
}

impl<T: Clone> HeldSessionCache<T> {
    const CAP: usize = 64;

    pub(crate) fn held(&self) -> Option<&T> {
        self.held.as_ref()
    }

    pub(crate) fn clear_held(&mut self) {
        self.held = None;
    }

    pub(crate) fn cached(&self, session: &shaman_protocol::SessionReference) -> Option<&T> {
        self.cache
            .iter()
            .rev()
            .find(|(key, _)| key == session)
            .map(|(_, entry)| entry)
    }

    pub(crate) fn sync_route(&mut self, open_route: Option<shaman_protocol::SessionReference>) {
        if open_route == self.session {
            return;
        }
        self.session = open_route;
        match self.session.clone() {
            None => self.held = None,
            Some(next) => {
                if let Some(cached) = self.cached(&next).cloned() {
                    self.held = Some(cached);
                }
            }
        }
    }

    pub(crate) fn record_live(&mut self, value: T) {
        if let Some(route) = self.session.clone() {
            if let Some(pos) = self.cache.iter().position(|(key, _)| *key == route) {
                self.cache.remove(pos);
            }
            self.cache.push((route, value.clone()));
            if self.cache.len() > Self::CAP {
                self.cache.remove(0);
            }
        }
        self.held = Some(value);
    }

    pub(crate) fn rename_origins_with(
        &mut self,
        renames: &shaman_client_model::remotes::RemoteRenames,
        mut rename_value: impl FnMut(&mut T, &shaman_client_model::remotes::RemoteRenames),
    ) {
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
        if let Some(held) = &mut self.held {
            rename_value(held, renames);
        }
        for (session, value) in &mut self.cache {
            renames.apply_reference(session);
            rename_value(value, renames);
        }
    }
}

impl Window {
    /// Whether the open route cannot render held/cached session UI because opening failed or it
    /// is waiting on an unreachable Remote.
    pub(crate) fn open_route_blocked(&self) -> bool {
        let open = self.model.open();
        open.opening_error().is_some() || open.waiting_for_remote().is_some()
    }
    /// The window as it opens on `channel`, laid out for this build's platform and starting its Server, which it asks
    /// for again through `start`, standing where `paths` says its user's home is. Its frame, its panes and the form it
    /// paints in are what [`layout::opening`] makes of the OS with no Server's Settings in hand, which nothing else sets
    /// at start; once the Settings arrive the window takes what that makes of them ([`Window::take_opening`]).
    pub(crate) fn opening(
        channel: Channel,
        start: StartRequests,
        services: Services,
        paths: &dyn Paths,
    ) -> Window {
        let opening = layout::opening(None, Platform::current());
        Window::opened_as(opening, channel, start, services, paths)
    }

    /// The window as it opens as `opening` says, every part of it: its frame, its panes, the scope its Sidebar answers
    /// for and the form it paints in until its Server's Settings arrive.
    pub(crate) fn opened_as(
        opening: Opening,
        channel: Channel,
        start: StartRequests,
        services: Services,
        paths: &dyn Paths,
    ) -> Window {
        // Where the window stands until its Server says where it opens (`Window::resolve_landing`), and where it falls
        // back on then: its user's home, as a window opened from the OS has no other place of its own.
        let home = paths.home().unwrap_or_default();
        let mut model = Box::new(ClientModel::new(Workspace::directory(home)));
        model.hold_paired_remote_catalogs(true);
        model.sidebar_mut().seed_scope(opening.scope);
        Window {
            size: opening.size,
            viewport: [opening.size.width, opening.size.height],
            layout_width: opening.size.width,
            #[cfg(any(debug_assertions, test))]
            narrow_picker_preview: false,
            platform: opening.platform,
            local_machine: services.hostname.read(),
            panes: opening.panes,
            opened_pinned: opening.pinned,
            channel,
            server: ServerStanding::opening(),
            keys_held_by: None,
            start,
            services,
            timings: Timings::default(),
            development: cfg!(debug_assertions),
            theme: Theme::NEUTRAL,
            model,
            replier: None,
            composer: TextEdit::new(""),
            composing: None,
            composer_completion: crate::composer::ComposerCompletion::default(),
            composer_pills: crate::composer::ComposerPills::default(),
            composer_attachments: crate::composer::ComposerAttachments::default(),
            skill_catalog: crate::composer::SkillCatalogState::default(),
            composer_box_top: 0.0,
            armed: None,
            queue: crate::composer::QueueView::default(),
            intervention_arming: None,
            intervention_focused: None,
            questionnaire_input: TextEdit::default(),
            questionnaire_input_for: None,
            sidebar: sessions::Sidebar::default(),
            keys_on_access_bar: false,
            pickers: crate::pickers::Pickers::default(),
            dialogs: crate::dialogs::SessionDialogs::default(),
            palette: crate::palette::PaletteViewState::default(),
            settings: Box::default(),
            metrics: crate::metrics::MetricsView::default(),
            issues: Box::default(),
            network_map: Box::default(),
            pr: Box::default(),
            onboarding: crate::onboarding::OnboardingView::default(),
            titled: false,
            resolution: Resolution::default(),
            exchange_epoch: std::time::Instant::now(),
            session_clock: SessionClock::system(),
            counted: None,
            transcript_foot: transcript::foot::Foot::default(),
            transcript_focus: transcript::TranscriptFocus::default(),
            markdown_copy: crate::markdown_copy::MarkdownCopyState::default(),
            diffs: Box::default(),
            pictures: crate::pictures::PictureStore::new(),
            forge_media: crate::forge_media::ForgeMediaStore::default(),
            visuals: crate::visuals::VisualStore::new(),
            mermaid: crate::mermaid::MermaidState::default(),
            notices: notice_strip::NoticeStrip::default(),
            shell_env_notices: 0,
            server_log: None,
            aside_focused: false,
            aside_state: aside::AsideState::default(),
            band_state: band::BandState::default(),
            subagent_focus: crate::subagent::SubagentFocus::default(),
            restart: restart::RestartState::default(),
            update: crate::update::UpdateView::default(),
            invite_opener: None,
            offer_setup: false,
            interactive_setup: None,
            interactive: None,
            invite_field: rune::TextEdit::new(""),
            wsl: crate::wsl::WslView::default(),
            synced_surface: None,
            menu_bar: None,
            withdrawn_on_focus: None,
            pending_announcements: Vec::new(),
        }
    }

    /// Takes what the window opens with under its Server's Settings, now they have first arrived: which panes show,
    /// given way to the window as it is laid out now, and the scope the Sidebar answers for. Each has its say once, as
    /// the TUI's do; what the reader does after is theirs, and later Settings leave it alone. The frame is the one the
    /// window opened with, and the form follows the Settings as they move (`appearance.mode` is no Setting of a
    /// launch alone).
    pub(crate) fn take_opening(&mut self) {
        let opening = layout::opening(Some(self.model.settings()), self.platform);
        self.panes.reopen(opening.panes);
        let sidebar = self.model.sidebar_mut();
        let before = sidebar.scope().clone();
        sidebar.seed_scope(opening.scope);
        // Everywhere is listed Origin by Origin, so the window's first ask, made before the Settings arrived, is made
        // again as Everywhere asks it; a narrower scope draws from the one listing already asked for.
        if *sidebar.scope() != before && *sidebar.scope() == SidebarListingScope::Everywhere {
            sidebar.ask_for_sessions();
        }
    }

    /// Whether a modal overlay (the reconnect overlay, the Restart dialog, the Diff Sheet, a picker dialog, a
    /// Session/Icon dialog, the settings view, the picture viewer, or the Command Palette) currently stands over the
    /// main view.
    pub(crate) fn overlay_open(&self) -> bool {
        self.work_open() || self.overlay_beside_work_open()
    }

    /// Whether any of them but the work on pull requests' own stands open: what may stand over its dialogs.
    pub(crate) fn overlay_beside_work_open(&self) -> bool {
        self.reconnect_overlay_open()
            || self.applying_overlay_open()
            || self.update.is_open()
            || self.restart_dialog_open()
            || self.model.diff_sheet().is_some()
            || self.has_picker_open()
            || self.dialogs.is_open()
            || self.settings.is_open()
            || self.onboarding.is_open()
            || (!self.offer_setup && self.model.invite_review().is_some())
            || self.model.wsl().is_open()
            || self.viewer_open()
            || self.forge_media.lightbox_open()
            || self.visual_viewer_open()
            || self.mermaid_viewer_open()
            || self.issue_dialog_open()
            || self.model.command_palette().is_open()
    }

    /// Whether anything currently stands over the window: a whole-window state (not attached to a Server), a modal
    /// overlay ([`Window::overlay_open`]), or an open menu ([`Window::has_open_menu`]).
    pub(crate) fn window_covered(&self) -> bool {
        !matches!(self.server, ServerStanding::Attached)
            || self.overlay_open()
            || self.has_open_menu()
    }

    /// Tells the model which pane/surface holds the keyboard without altering Rune's focus inside it.
    pub(crate) fn set_model_focus(&mut self, surface: FocusedSurface) {
        if self.model.focused_surface() != surface {
            let _ = self.apply(ClientEvent::Reader(ReaderAct::FocusSurface(surface)));
        }
    }

    /// Called when Rune moves focus (via press, Tab, or F6) into `surface`: tells the model which surface now holds
    /// the keys and marks that surface synchronized so `poll` does not override the specific control inside it.
    pub(crate) fn surface_entered_from_view(&mut self, surface: FocusedSurface) {
        self.set_model_focus(surface);
        match surface {
            FocusedSurface::Aside => {
                self.transcript_focus.clear();
                self.aside_focused = true;
                self.composer.focused = false;
                self.sidebar.search.focused = false;
            }
            FocusedSurface::Sidebar => {
                self.transcript_focus.clear();
                self.leave_aside();
                self.composer.focused = false;
                if self.sidebar.highlighted.is_none() {
                    self.seed_sidebar_highlight();
                }
            }
            FocusedSurface::NoticeStrip => {
                self.transcript_focus.clear();
                self.leave_aside();
                self.composer.focused = false;
                self.sidebar.search.focused = false;
            }
            FocusedSurface::Transcript => {
                self.leave_aside();
                self.composer.focused = false;
                self.sidebar.search.focused = false;
            }
            FocusedSurface::Main => {
                self.transcript_focus.clear();
                self.leave_aside();
                self.sidebar.search.focused = false;
            }
        }
        self.synced_surface = Some(self.model.key_surface());
    }

    /// Called when Rune moves focus out of `surface`: clears pane-specific flags and returns the model's focused
    /// surface to `Main` unless another surface takes focus immediately after (or a Sidebar menu is standing open).
    /// Marks the resulting surface synchronized so `sync_focus` does not hijack Tab/Shift+Tab onto a toolbar button
    /// or other control back to the composer.
    pub(crate) fn surface_left_from_view(&mut self, surface: FocusedSurface) {
        if self.model.command_palette().is_open() {
            return;
        }
        if surface == FocusedSurface::Aside {
            self.leave_aside();
        }
        if surface == FocusedSurface::Sidebar
            && (self.sidebar.choosing_scope
                || self.sidebar.menu.is_some()
                || self.sidebar.unreachable_menu.is_some())
        {
            return;
        }
        if self.model.focused_surface() == surface {
            self.set_model_focus(FocusedSurface::Main);
        }
        self.synced_surface = Some(self.model.key_surface());
    }

    /// Shows or hides the Sidebar ("Toggle sidebar", ⌘B / Ctrl+B), moving no keys unless hiding the Sidebar while
    /// the Sidebar itself held focus, in which case keys return to the main view's foot.
    pub(crate) fn toggle_sidebar(&mut self, tx: &mut Tx) {
        let was_sidebar = self.model.key_surface() == KeySurface::Sidebar;
        self.panes.toggle_sidebar();
        if !self.panes.sidebar.is_open() && !self.panes.sidebar.is_peeking() && was_sidebar {
            self.sidebar.search.focused = false;
            self.focus_main_foot(tx);
        }
    }

    /// Shows or hides the Aside ("Toggle aside", ⇧⌘B / Ctrl+Shift+B), moving no keys unless hiding the Aside while
    /// the Aside itself held focus, in which case keys return to the main view's foot.
    pub(crate) fn toggle_aside(&mut self, tx: &mut Tx) {
        let was_aside = self.aside_focused || self.model.key_surface() == KeySurface::Aside;
        self.panes.toggle_aside();
        if !self.panes.aside.is_open() && was_aside {
            self.focus_main_foot(tx);
        }
    }

    /// Puts the keys in the Sidebar's search box ("Switch session", ⌘L / Ctrl+L), opening the Sidebar docked or as a
    /// peek if it is shut, and seeding the highlighted row.
    pub(crate) fn switch_session(&mut self, _tx: &mut Tx) {
        self.leave_aside();
        self.model.close_subagent_picker();
        self.panes.open_or_peek_sidebar();
        self.set_model_focus(FocusedSurface::Sidebar);
        self.seed_sidebar_highlight();
        self.composer.focused = false;
        self.sidebar.search.focused = true;
        self.synced_surface = Some(self.model.key_surface());
    }
}

/// The Rune app for a window opening as `window`, as the executable runs it and a test drives it headless.
pub(crate) fn app(window: Window) -> App<Window> {
    // The window comes from `App::init` below. Rune requires a plain function as the spec's own `init` too, which is
    // never called.
    icons::register();
    let spec = AppSpec {
        scenes: scenes(),
        setup: Some(|window: &mut Window, waker| {
            window.settings.notification_permission.wake = waker.clone();
            window
                .pictures
                .attach_image_cache(rune::ImageCache::new(waker.clone()));
            window
                .forge_media
                .attach_image_cache(rune::ImageCache::new(waker.clone()));
            window
                .visuals
                .attach_image_cache(rune::ImageCache::new(waker.clone()));
            window.visuals.attach_waker(waker);
            window
                .composer_attachments
                .redecode_previews(&window.pictures);
        }),
        poll: Some(poll),
        on_key: Some(Window::handle_app_key),
        ..AppSpec::new(
            "Shaman",
            window.size.points(),
            || unreachable!("App::init supplies the window"),
            view,
        )
    };
    let app = App::new(spec)
        .init(move || window)
        .on_focus(Window::focus_changed);
    // Where no frame of the system's stands above the band, Rune keeps the window's own controls over it.
    if Platform::current().keeps_system_frame() {
        app
    } else {
        app.titlebar(Titlebar::new(BAND))
    }
}

/// What the window does at the start of every frame, and again after any handler that changed its state: names its
/// Channel in its title once, takes note of what the reader did to the panes, lets an interrupt armed too long ago
/// lapse, draws the Sidebar again where its live work's durations have moved, waits on what a whole-window state
/// waits on, and counts the time the open Session's work has been under way.
fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    // Where Rune's `AppSpec::title` took a `String`, the title would be the spec's and this would go: see `titled`.
    if !window.titled {
        tx.set_title(sessions::window_title(&window.channel));
        window.titled = true;
    }
    window.panes.settle();
    // If the controlled Sidebar search field was blurred programmatically (`sidebar.search.focused = false`)
    // while Rune still holds focus on `"sidebar-search"` before this frame's commit, reconcile
    // `FocusedSurface::Sidebar` back to `Main` before `approval::poll` runs so a waiting Intervention
    // presents on the same frame without firing synchronously inside `surface_left_from_view`.
    if window.model.focused_surface() == FocusedSurface::Sidebar
        && !window.sidebar.search.focused
        && !window.sidebar.choosing_scope
        && window.sidebar.menu.is_none()
        && window.sidebar.unreachable_menu.is_none()
        && tx.focus_within("sidebar-search")
    {
        window.set_model_focus(FocusedSurface::Main);
    }
    let lapsed = crate::composer::poll(window, clock, tx);
    let approval = crate::approval::poll(window, clock, tx);
    let ticked = sessions::poll(window, clock, tx);
    let invite = window.poll_invite(tx);
    band::poll(window);
    let aside_tick = aside::poll(window, clock, tx);
    let subagent = crate::subagent::poll(window, tx);
    let whole = whole_window::poll(window, clock, tx);
    let counted = transcript::poll(window, tx);
    let markdown_copy = window.markdown_copy.poll(clock, tx);
    let pictures = window.poll_pictures(clock, tx);
    let forge_media = window.poll_forge_media(clock, tx);
    let visuals = window.poll_visuals(tx);
    let mermaid = window.poll_mermaid_viewer(tx);
    let diffs = window.sync_diffs();
    let update = window.poll_update(clock, tx);
    let integrations = window.poll_integrations(tx);
    let notification_permission = window.poll_notification_permission();
    let issues = window.poll_issues(tx);
    let work = window.poll_work(tx);
    let netmap = crate::network_map::poll(window, clock, tx);
    let mut focus = sync_focus(window, tx);
    focus |= crate::restricted::poll(window, tx);
    window.speak_announcements(tx);
    crate::menu_bar::sync(window);
    whole
        || lapsed
        || approval
        || ticked
        || invite
        || aside_tick
        || subagent
        || counted
        || markdown_copy
        || pictures
        || forge_media
        || visuals
        || mermaid
        || diffs
        || update
        || integrations
        || notification_permission
        || issues
        || work
        || netmap
        || focus
}

/// Keeps Rune's focus aligned whenever the model moves [`KeySurface`], and rescues focus if a pane that held the
/// keyboard closes (e.g. via its toggle button or window resize).
fn sync_focus(window: &mut Window, tx: &mut Tx) -> bool {
    if window.dedicated_view_open() {
        window.synced_surface = None;
        return false;
    }
    if !matches!(window.server, ServerStanding::Attached)
        || window.reconnect_overlay_open()
        || window.restart_dialog_open()
        || window.dialogs.is_open()
        || window.settings.is_open()
        || window.onboarding.is_open()
        || window.model.invite_review().is_some()
        || window.model.wsl().is_open()
        || window.viewer_open()
        || window.forge_media.lightbox_open()
        || window.visual_viewer_open()
        || window.mermaid_viewer_open()
        || window.update.is_open()
        || window.applying_overlay_open()
        || window.work_open()
    {
        window.synced_surface = None;
        return false;
    }
    let mut changed = false;
    // If the Sidebar was closed (e.g. by its toggle button or window narrowing) while holding focus, return the keys
    // cleanly to the main view's foot.
    if window.model.focused_surface() == FocusedSurface::Sidebar
        && !window.panes.sidebar.is_open()
        && !window.panes.sidebar.is_peeking()
        && !window.sidebar.choosing_scope
        && window.sidebar.menu.is_none()
        && window.sidebar.unreachable_menu.is_none()
    {
        window.sidebar.search.focused = false;
        window.focus_main_foot(tx);
        changed = true;
    }
    // If the Aside was closed (e.g. by window narrowing) while holding focus, return the keys cleanly to the main
    // view's foot.
    if window.model.focused_surface() == FocusedSurface::Aside && !window.panes.aside.is_open() {
        window.focus_main_foot(tx);
        changed = true;
    }
    let current = window.model.key_surface();
    if window.synced_surface == Some(current) {
        return changed;
    }
    window.synced_surface = Some(current);
    match current {
        KeySurface::Sidebar => {
            window.leave_aside();
            window.queue.focused = false;
            window.composer.focused = false;
            window.sidebar.search.focused = true;
            changed = true;
        }
        KeySurface::Aside => {
            window.aside_focused = true;
            window.queue.focused = false;
            window.composer.focused = false;
            window.sidebar.search.focused = false;
            tx.focus_when_shown("aside", false);
            changed = true;
        }
        KeySurface::SubagentPicker => {
            window.leave_aside();
            window.queue.focused = false;
            window.composer.focused = false;
            window.sidebar.search.focused = false;
            tx.focus_when_shown(crate::subagent::SUBAGENT_PICKER_KEY, false);
            changed = true;
        }
        KeySurface::QueuedPrompts => {
            window.leave_aside();
            window.composer.focused = false;
            window.sidebar.search.focused = false;
            window.queue.focused = true;
            tx.focus_when_shown(crate::composer::queue::QUEUED_PROMPTS_KEY, true);
            changed = true;
        }
        KeySurface::Intervention => {
            window.leave_aside();
            window.queue.focused = false;
            window.composer.focused = false;
            window.sidebar.search.focused = false;
            window.focus_open_intervention(tx);
            changed = true;
        }
        KeySurface::SubagentBar => {
            window.leave_aside();
            window.queue.focused = false;
            window.composer.focused = false;
            window.sidebar.search.focused = false;
            tx.focus_when_shown(crate::subagent::SUBAGENT_BAR_KEY, false);
            changed = true;
        }
        KeySurface::Composer => {
            if !window.has_open_menu() {
                window.leave_aside();
                window.queue.focused = false;
                window.sidebar.search.focused = false;
                window.composer.focused = true;
                tx.focus_when_shown("composer", false);
                changed = true;
            }
        }
        KeySurface::CommandPalette
        | KeySurface::ModelPicker
        | KeySurface::DirectoryBrowser
        | KeySurface::WorktreePicker
        | KeySurface::WorkspacePicker
        | KeySurface::DiffSheet => {
            window.leave_aside();
            window.queue.focused = false;
            window.composer.focused = false;
            window.sidebar.search.focused = false;
        }
        KeySurface::Transcript => {
            window.focus_transcript(tx);
            changed = true;
        }
        KeySurface::NoticeStrip => {}
    }
    changed
}

/// The scenes a debug or test build pictures and tests the window in; a release build holds none.
fn scenes() -> &'static [Scene] {
    #[cfg(any(debug_assertions, test))]
    {
        crate::scenes::SCENES
    }
    #[cfg(not(any(debug_assertions, test)))]
    {
        &[]
    }
}

/// Draws the window: while there is no Server to draw from, the band across its top and the whole-window state
/// beneath it; once there is, its three panes, the Sidebar the window's full height, the main view beside it and the
/// Aside on the far side, under the band.
pub(crate) fn view(window: &Window, cx: &mut Cx<Window>) -> El {
    // The OS's form is read only where the mode pins none: what a pinned form forces on the frame echoes back as it.
    let form = theme::form(window.pinned(), || {
        window.services.appearance.system(cx.env())
    });
    window.mermaid.set_form(form);
    let styles = theme::styles(window.theme, form);
    window.visuals.sync_theme(&styles, window.theme, form);
    let kit = &styles.kit;
    // An element with no ring of its own takes the kit's, where Rune would draw the OS's accent.
    cx.focus_ring(FOCUS_RING_WIDTH, FOCUS_RING_OFFSET, kit.c.border_focus);
    let controls = Controls::of(window.platform, cx.chrome_insets());
    let root = col()
        .key("window")
        .w_full()
        .h_full()
        .fill(kit.c.bg_base)
        // The panes give way to a window short of room as it is laid out.
        .on_layout(|window: &mut Window, rect| {
            window.viewport = [rect[2], rect[3]];
            window.layout_width = rect[2];
            window.panes.fit(rect[2]);
        })
        // A command's chord, as the catalog declares it, wherever the keys are, the composer's field among them, which
        // takes keys before the window would. Under a whole-window state, the reconnect overlay, or a modal/sheet,
        // chords do nothing (macOS ⌘Q / ⌘W still quit).
        .on_key_preview(Window::resolve_window_key);
    match &window.server {
        ServerStanding::WholeWindow(state) => {
            let root = root
                .child(whole_window_band(kit, controls))
                .child(whole_window::view(window, state, kit));
            // Shaman updated under a window its run has ended in still says so, and offers "Quit" should it stay.
            let mut layer = Vec::new();
            crate::update::applying_view(window, kit, &mut layer);
            if layer.is_empty() {
                root
            } else {
                rune_kit::root(root, layer)
            }
        }
        ServerStanding::Attached => {
            if window.onboarding.is_open() {
                let mut layer = Vec::new();
                let canvas = crate::onboarding::view(window, kit, controls);
                crate::pickers::view(window, kit, &mut layer);
                restart::view(window, kit, &mut layer);
                reconnect::view(window, kit, &mut layer);
                crate::update::applying_view(window, kit, &mut layer);
                return rune_kit::root(root.child(canvas), layer);
            }
            let root = if !window.overlay_open()
                && let Some(id) = window.pending_offer_claim()
            {
                root.child(
                    rune::el()
                        .key(format!("offer-claim-{id}"))
                        .a11y_hidden()
                        .h(0.)
                        .on_layout(move |w: &mut Window, _| w.claim_offer(id)),
                )
            } else {
                root
            };
            // A new marker gets a layout callback even if the viewport did not change.
            let root = if !window.overlay_open()
                && let Some(id) = window.model.pending_login_claim()
            {
                root.child(
                    rune::el()
                        .key(format!("login-claim-{id}"))
                        .a11y_hidden()
                        .h(0.0)
                        .on_layout(|w: &mut Window, _| {
                            let claims = w.model.take_login_claims();
                            if !claims.is_empty() {
                                w.reply(
                                    claims
                                        .into_iter()
                                        .map(|(a, id)| {
                                            crate::run::Ask::Own(
                                                crate::run::OwnRequest::ClaimLogin(a, id),
                                            )
                                        })
                                        .collect(),
                                );
                            }
                        }),
                )
            } else {
                root
            };
            let version = styles_version(window.theme, form, window.copies_markdown_selection());
            // What stands over the panes: the Sidebar's card and menus, any open sheet or picker dialog, and — last,
            // above everything else — the reconnect overlay when this machine's own Server is lost past its 1-second
            // grace.
            let mut layer = Vec::new();
            let panes = panes(
                window,
                &styles,
                controls,
                version,
                cx.is_reduced_motion(),
                &mut layer,
            );
            #[cfg(test)]
            crate::forge_media::posed(window, kit, &mut layer);
            crate::palette::view(window, kit, &mut layer);
            diff_sheet::view(window, &styles, &mut layer);
            crate::issues::create::view(window, &styles, &mut layer);
            crate::dialogs::view(window, kit, &mut layer);
            crate::pr::links::view(window, kit, &mut layer);
            crate::pr::watches::view(window, kit, &mut layer);
            crate::pr::actions::view(window, kit, &mut layer);
            crate::pr::checkout::view(window, kit, &mut layer);
            crate::settings::view(window, kit, &mut layer);
            crate::pickers::view(window, kit, &mut layer);
            crate::pictures::viewer::view(window, kit, cx.is_reduced_motion(), &mut layer);
            crate::forge_media::view(window, kit, cx.is_reduced_motion(), &mut layer);
            crate::visuals::view(window, &styles, cx.is_reduced_motion(), &mut layer);
            crate::mermaid::viewer::view(window, &styles, &mut layer);
            crate::update::band::popover(window, &styles, version, &mut layer);
            crate::update::sheet_view(window, &styles, version, &mut layer);
            crate::update::confirm_view(window, kit, &mut layer);
            crate::wsl::view(window, kit, &mut layer);
            crate::invite::view(window, kit, &mut layer);
            restart::view(window, kit, &mut layer);
            reconnect::view(window, kit, &mut layer);
            // An apply stands over everything, the reconnect overlay its own recovery would stand among it.
            crate::update::applying_view(window, kit, &mut layer);
            rune_kit::root(root.child(panes), layer)
        }
    }
}

/// The band a whole-window state stands under: the app's name, clear of the window's own controls.
fn whole_window_band(kit: &rune_kit::Kit, controls: Controls) -> El {
    row()
        .key("band")
        .w_full()
        .h(BAND)
        .items_center()
        .pl(controls.leading + BAND_INSET)
        .pr(controls.trailing + BAND_INSET)
        .fill(kit.c.layer_01)
        .border_sides([0.0, 0.0, 1.0, 0.0], kit.c.border_base)
        .child(
            text("Shaman")
                .key("band-title")
                .font(kit.ty.ui_medium)
                .color(kit.c.text_base),
        )
        // A drag on the band moves the window on every platform, as one on the panes' band does: Rune's split view
        // marks its bands so and offers no way not to, and under Linux's system frame it moves the window as a
        // drag on the frame would.
        .window_drag()
}

impl Window {
    /// Whether a full-work-area dedicated view (Usage Metrics, Issues, or Network map) is open in
    /// place of the Session transcript.
    pub(crate) fn dedicated_view_open(&self) -> bool {
        self.metrics.is_open() || self.issues_open() || self.network_map_open()
    }
}

/// The three panes, once there is a Server to draw from, on Rune's split view with its main pane flat: the Sidebar,
/// listing this machine's Sessions, with its toggle in the band above it, after the traffic lights on a Mac; the main
/// view, the Session open, under the band that holds its header and the Aside's toggle; and the Aside. A closed
/// Sidebar peeks over the main view from the window's leading edge or its toggle. `version` names the styles they are
/// drawn in.
fn panes(
    window: &Window,
    styles: &theme::Styles,
    controls: Controls,
    version: u64,
    reduced_motion: bool,
    layer: &mut Vec<El>,
) -> El {
    let kit = &styles.kit;
    let issues = window.issues_open();
    let network_map = window.network_map_open();
    let main_body = if issues {
        crate::issues::reader::view(window, styles, version, layer)
    } else if network_map {
        crate::network_map::view::view_main(
            window,
            &crate::network_map::MapTarget::InPlace,
            kit,
            reduced_motion,
        )
    } else if window.metrics.is_open() {
        crate::metrics::view::view_main(window, styles)
    } else {
        transcript::view(window, styles, version)
    };
    let aside_body = if issues {
        crate::issues::inspector::view(window, styles, layer)
    } else if network_map {
        crate::network_map::view::view_inspector(
            window,
            &crate::network_map::MapTarget::InPlace,
            kit,
        )
    } else if window.metrics.is_open() {
        crate::metrics::view::view_inspector(window, styles)
    } else {
        aside::view(window, kit)
    };
    let sidebar_body = if issues {
        crate::issues::inbox::view(window, styles, layer)
    } else {
        sessions::view(window, kit, layer)
    };

    let mut main = col()
        .key("main")
        .w_full()
        .h_full()
        .min_h(0.0)
        .accepts_drag(|window: &Window, _| window.composer_accepts_drops())
        .on_drop_hover(|window: &mut Window, over, tx| {
            window.drop_hover(over, tx.drag_paths());
        })
        .on_drop_files(|window: &mut Window, files, _| {
            window.handle_dropped_files(files);
        })
        .child(notice_strip::view(window, kit))
        .child(
            row()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .child(main_body),
        );
    if let Some(veil) = crate::composer::attachments::drop_veil(window, kit) {
        main = main.child(veil);
    }
    SplitView::new(main)
        .sidebar(
            &window.panes.sidebar,
            |window: &mut Window| &mut window.panes.sidebar,
            sidebar_body,
        )
        .inspector(
            &window.panes.aside,
            |window: &mut Window| &mut window.panes.aside,
            aside_body,
        )
        .toolbar(band::view(window, kit, controls, layer))
        .titlebar_inset(controls.leading)
        .sidebar_toggle(
            SidebarToggle::new().shortcut(crate::chords::sidebar_toggle_shortcut_spec()),
        )
        .flat_main(true)
        .sidebar_peek(SidebarPeek::new().below(BAND))
        .reduced_motion(reduced_motion)
        .build(kit)
}

/// What names the styles a view is drawn in, the theme, its form, and whether Markdown selections
/// copy raw Markdown source, so a drawing kept against it is drawn again when any of those change.
fn styles_version(theme: Theme, form: theme::Form, copy_markdown: bool) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    theme.identity().hash(&mut hasher);
    form.is_dark().hash(&mut hasher);
    copy_markdown.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use rune::Runtime;
    use shaman_client_model::sidebar::SidebarListingScope;
    use shaman_protocol::{AppearanceMode, AsideVisibility, SidebarScope, SidebarVisibility};

    use super::*;
    use crate::layout::{ASIDE, MAIN_FLOOR, OPENING_SIZE, SIDEBAR, least_width};
    use crate::os::Asked;
    use crate::testing::{
        Opened, Opening, answered, element, find, land, pose, press, rect, settings, settings_as,
    };
    use crate::theme::Form;

    /// The window as it opens under an OS whose form is `os`, laid out for `platform`.
    fn drawn(platform: Platform, os: Form) -> Runtime<Window> {
        let mut rt = Opening::new().os(os).open().rt;
        pose(&mut rt, platform.name());
        rt
    }

    /// Frames until the panes' springs have settled.
    fn settled(rt: &mut Runtime<Window>) {
        for _ in 0..8 {
            rt.frame(0.25);
        }
    }

    /// The window `width` points wide, as the reader leaves it, once its panes have given way and settled.
    fn resized(rt: &mut Runtime<Window>, width: f32) {
        rt.set_viewport((width, OPENING_SIZE.height), 2.0);
        rt.frame(0.0);
        settled(rt);
    }

    /// The narrowest window all three panes fit in at the widths they open at, and the narrowest the Sidebar fits in.
    const ALL_THREE: f32 = least_width(SIDEBAR.opens_at + ASIDE.opens_at);
    const SIDEBAR_ALONE: f32 = least_width(SIDEBAR.opens_at);
    /// A window too narrow for the Sidebar, and one wider than all three need.
    const NARROW: f32 = SIDEBAR_ALONE - 8.0;
    const WIDE: f32 = ALL_THREE + 120.0;

    /// Which panes show, as the window draws them: the Sidebar's and the Aside's.
    fn showing(rt: &Runtime<Window>) -> (bool, bool) {
        let shown = |key| rect(rt, key).w > 0.5;
        (shown("sidebar-pane"), shown("inspector-pane"))
    }

    #[test]
    fn each_platforms_band_keeps_clear_of_its_controls() {
        for platform in Platform::ALL {
            let mut rt = drawn(platform, Form::Light);
            settled(&mut rt);
            let name = platform.name();
            let room = platform.controls_at_rest();
            let window = rect(&rt, "window");
            let sidebar = rect(&rt, "sidebar-pane");
            let band = rect(&rt, "toolbar");
            let toggle = rect(&rt, "sidebar-toggle");
            let aside_toggle = rect(&rt, "aside-toggle");
            let main = rect(&rt, "main-pane");
            let aside = rect(&rt, "inspector-pane");
            assert_eq!(
                (sidebar.x, sidebar.y, sidebar.w, sidebar.h),
                (0.0, 0.0, SIDEBAR.opens_at, window.h),
                "{name}: the Sidebar the window's full height, at its leading edge"
            );
            assert_eq!(
                (band.x, band.y, band.h),
                (sidebar.right(), 0.0, BAND),
                "{name}: the band across the top beside it"
            );
            assert_eq!(
                band.right(),
                window.w,
                "{name}: to the window's trailing edge"
            );
            assert_eq!(
                main.x,
                sidebar.right(),
                "{name}: the main view beside the Sidebar"
            );
            assert_eq!(main.y, band.bottom(), "{name}: under the band");
            assert_eq!(
                (aside.x, aside.y, aside.w),
                (main.right(), band.bottom(), ASIDE.opens_at),
                "{name}: the Aside on the far side, under the band"
            );
            assert_eq!(aside.right(), window.w);
            assert!(
                toggle.x >= room.leading && toggle.bottom() <= BAND,
                "{name}: the Sidebar's toggle in the band above the Sidebar, after the controls before it: {toggle:?}"
            );
            let clear = rect(&rt, "band-clear");
            assert_eq!(
                clear.w, room.trailing,
                "{name}: the band keeps their room clear"
            );
            assert!(
                aside_toggle.right() <= clear.x && clear.right() <= window.w,
                "{name}: the Aside's toggle before that room: {aside_toggle:?}"
            );
            assert!(
                aside_toggle.x > rect(&rt, "band-header").x,
                "{name}: the toggle at the band's end, after the header"
            );
        }
    }

    #[test]
    fn each_platform_lays_its_band_out_by_its_insets() {
        let at = |platform, key| rect(&drawn(platform, Form::Light), key);
        // The traffic lights' 76 points, then the toggle 8 past them; 12 from the edge where there are none.
        assert_eq!(at(Platform::Mac, "sidebar-toggle").x, 76.0 + 8.0);
        assert_eq!(at(Platform::Windows, "sidebar-toggle").x, 12.0);
        assert_eq!(at(Platform::Linux, "sidebar-toggle").x, 12.0);
        // Three caption buttons of 46 points over the band's trailing end on Windows; nothing on a Mac or Linux.
        assert_eq!(at(Platform::Windows, "band-clear").w, 138.0);
        assert_eq!(at(Platform::Mac, "band-clear").w, 0.0);
        assert_eq!(at(Platform::Linux, "band-clear").w, 0.0);
        assert!(
            at(Platform::Windows, "aside-toggle").right() <= OPENING_SIZE.width - 138.0,
            "the Aside's toggle stands before the caption buttons"
        );
    }

    #[test]
    fn this_platforms_controls_take_what_rune_says_they_do() {
        let rt = drawn(Platform::current(), Form::Light);
        let reported = rt.chrome_insets();
        let at_rest = Platform::current().controls_at_rest();
        assert_eq!(
            (reported.leading, reported.trailing),
            (at_rest.leading, at_rest.trailing),
            "Rune's window controls on {} take other room than the band keeps for them on the others",
            Platform::current().name()
        );
    }

    #[test]
    fn the_band_follows_what_rune_reports_of_this_platforms_window() {
        let mut rt = drawn(Platform::current(), Form::Light);
        // As in full screen, where the window's controls take nothing of the band.
        rt.set_chrome_insets(rune::ChromeInsets::default());
        rt.frame(0.0);
        settled(&mut rt);
        assert_eq!(rect(&rt, "sidebar-toggle").x, 12.0);
        assert_eq!(rect(&rt, "band-clear").w, 0.0);
        let mut reported = rune::ChromeInsets::default();
        reported.leading = 100.0;
        reported.trailing = 50.0;
        rt.set_chrome_insets(reported);
        rt.frame(0.0);
        settled(&mut rt);
        assert_eq!(rect(&rt, "sidebar-toggle").x, 100.0 + 8.0);
        assert_eq!(rect(&rt, "band-clear").w, 50.0);
    }

    #[test]
    fn a_whole_window_states_band_keeps_clear_of_each_platforms_controls() {
        for platform in Platform::ALL {
            let mut rt = Opening::new().open().rt;
            rt.update(move |window, _| window.platform = platform);
            pose(&mut rt, "start-failed");
            let name = platform.name();
            let room = platform.controls_at_rest();
            let band = rect(&rt, "band");
            let title = rect(&rt, "band-title");
            assert_eq!((band.y, band.h), (0.0, BAND), "{name}");
            assert!(title.x >= room.leading + BAND_INSET, "{name}: {title:?}");
            assert!(
                title.right() <= band.w - room.trailing - BAND_INSET,
                "{name}: {title:?}"
            );
            assert!(find(&rt, "sidebar-pane").is_none(), "{name}: no panes");
        }
    }

    // ---- What gives way ----

    #[test]
    fn a_window_short_of_room_closes_the_aside_first_then_the_sidebar_and_opens_them_as_it_returns()
    {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        assert_eq!(showing(&rt), (true, true));
        resized(&mut rt, ALL_THREE);
        assert_eq!(
            showing(&rt),
            (true, true),
            "room for all three, to the point"
        );
        resized(&mut rt, ALL_THREE - 1.0);
        assert_eq!(showing(&rt), (true, false), "the Aside gives way first");
        assert!(rect(&rt, "main-pane").w >= MAIN_FLOOR);
        resized(&mut rt, NARROW);
        assert_eq!(showing(&rt), (false, false), "then the Sidebar");
        assert_eq!(rect(&rt, "main-pane").w, NARROW);
        resized(&mut rt, SIDEBAR_ALONE);
        assert_eq!(showing(&rt), (true, false), "the Sidebar comes back first");
        resized(&mut rt, ALL_THREE);
        assert_eq!(showing(&rt), (true, true), "then the Aside");
    }

    #[test]
    fn a_pane_the_reader_closed_stays_closed_as_the_room_returns() {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        press(&mut rt, "aside-toggle");
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        assert_eq!(showing(&rt), (false, false));
        resized(&mut rt, NARROW);
        resized(&mut rt, WIDE);
        assert_eq!(showing(&rt), (false, false));
        press(&mut rt, "aside-toggle");
        settled(&mut rt);
        assert_eq!(showing(&rt), (false, true), "and opens as the reader asks");
    }

    #[test]
    fn a_pane_the_reader_opens_in_a_narrow_window_and_closes_again_stays_closed() {
        let mut rt = drawn(Platform::current(), Form::Light);
        resized(&mut rt, NARROW);
        assert_eq!(showing(&rt), (false, false));
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        assert!(showing(&rt).0, "the reader docks it");
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        resized(&mut rt, WIDE);
        assert_eq!(
            showing(&rt),
            (false, true),
            "the Sidebar the reader closed stays closed"
        );
    }

    #[test]
    fn closing_the_sidebar_makes_room_for_the_aside_the_window_closed_with_no_resize() {
        let mut rt = drawn(Platform::current(), Form::Light);
        resized(&mut rt, ALL_THREE - 1.0);
        assert_eq!(showing(&rt), (true, false));
        press(&mut rt, "sidebar-toggle");
        settled(&mut rt);
        assert_eq!(showing(&rt), (false, true));
    }

    /// Drags the grip keyed `grip` `by` points, its pane wider where `by` is outward.
    fn drag(rt: &mut Runtime<Window>, grip: &str, by: f32) {
        let grip = rect(rt, grip);
        let (x, y) = (grip.x + grip.w / 2.0, grip.y + grip.h / 2.0);
        rt.pointer_down(x, y);
        for step in 1..=4 {
            rt.pointer_move(x + by * step as f32 / 4.0, y);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(x + by, y);
        settled(rt);
    }

    #[test]
    fn dragging_the_sidebar_wider_than_the_window_has_room_for_closes_the_aside() {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        drag(&mut rt, "sidebar-grip", 400.0);
        let dragged = rt.state.panes.sidebar.width();
        assert!(
            !layout::least_width(dragged + ASIDE.opens_at).le(&OPENING_SIZE.width),
            "the drag leaves no room for the Aside: {dragged}"
        );
        assert_eq!(showing(&rt), (true, false), "so the Aside gives way");
        assert!(rect(&rt, "main-pane").w >= MAIN_FLOOR);
        drag(&mut rt, "sidebar-grip", -400.0);
        assert_eq!(
            showing(&rt),
            (true, true),
            "and comes back as it is dragged back"
        );
    }

    #[test]
    fn the_aside_toggle_says_what_it_does() {
        let mut rt = drawn(Platform::current(), Form::Light);
        let toggle = element(&rt, "aside-toggle");
        assert_eq!(toggle.role, "button");
        assert_eq!(toggle.label.as_deref(), Some(band::HIDE_ASIDE));
        press(&mut rt, "aside-toggle");
        assert_eq!(
            element(&rt, "aside-toggle").label.as_deref(),
            Some(band::SHOW_ASIDE)
        );
    }

    #[test]
    fn a_closed_sidebar_peeks_over_the_main_view_from_the_leading_edge_and_from_its_toggle() {
        let mut rt = drawn(Platform::current(), Form::Light);
        resized(&mut rt, NARROW);
        let main = rect(&rt, "main-pane");
        assert!(!rt.state.panes.sidebar.is_peeking());
        // The pointer rests at the window's leading edge, beneath the band.
        rt.pointer_move(4.0, OPENING_SIZE.height / 2.0);
        settled(&mut rt);
        assert!(rt.state.panes.sidebar.is_peeking(), "the edge peeks it");
        let floating = rect(&rt, "session-list");
        assert!(
            floating.x >= 0.0 && floating.w > 0.0 && floating.x < main.right(),
            "over the main view: {floating:?}"
        );
        assert_eq!(
            rect(&rt, "main-pane"),
            main,
            "and moves nothing of the layout"
        );
        // Leaving it ends the peek.
        rt.pointer_move(NARROW - 60.0, OPENING_SIZE.height / 2.0);
        settled(&mut rt);
        assert!(!rt.state.panes.sidebar.is_peeking());
        // Resting on the toggle peeks it too.
        let (x, y) = rt.find("sidebar-toggle").expect("the toggle");
        rt.pointer_move(x, y);
        settled(&mut rt);
        assert!(rt.state.panes.sidebar.is_peeking(), "the toggle peeks it");
    }

    #[test]
    fn a_dragged_width_lasts_while_the_app_runs_and_is_not_remembered_between_launches() {
        let mut rt = drawn(Platform::current(), Form::Light);
        settled(&mut rt);
        drag(&mut rt, "sidebar-grip", 60.0);
        let dragged = rt.state.panes.sidebar.width();
        assert!(dragged > SIDEBAR.opens_at, "the drag widened it: {dragged}");
        assert_eq!(rect(&rt, "sidebar-pane").w, dragged);
        // Through a Server lost and attached again, and the panes giving way and coming back.
        pose(&mut rt, "run-ended");
        pose(&mut rt, Platform::current().name());
        resized(&mut rt, NARROW);
        resized(&mut rt, WIDE);
        assert_eq!(rt.state.panes.sidebar.width(), dragged);
        // A launch opens at the width it always opens at.
        let again = drawn(Platform::current(), Form::Light);
        assert_eq!(again.state.panes.sidebar.width(), SIDEBAR.opens_at);
    }

    // ---- What the window opens with ----

    /// A window that opened and attached under Settings as `edit` leaves their defaults.
    fn opened_under(edit: impl FnOnce(&mut shaman_protocol::EffectiveSettings)) -> Runtime<Window> {
        let mut rt = Opening::new().open().rt;
        land(&mut rt, answered());
        land(&mut rt, settings_as(edit));
        assert!(matches!(rt.state.server, ServerStanding::Attached));
        settled(&mut rt);
        rt
    }

    #[test]
    fn with_no_servers_settings_the_window_opens_as_the_one_function_says() {
        let opened = Opening::new().open();
        let window = &opened.rt.state;
        let opening = layout::opening(None, Platform::current());
        assert_eq!(window.size, opening.size);
        assert_eq!(window.platform, opening.platform);
        assert_eq!(
            (window.panes.sidebar, window.panes.aside),
            (opening.panes.sidebar, opening.panes.aside)
        );
        assert_eq!(window.pinned(), opening.pinned);
        assert_eq!(opening.pinned, None, "it paints in the OS's form");
        assert_eq!(
            window.model.sidebar().scope(),
            &SidebarListingScope::AllWorkspaces
        );
        assert!(
            find(&opened.rt, "sidebar-pane").is_none(),
            "and draws no panes yet"
        );
    }

    #[test]
    fn every_part_of_the_opening_value_is_what_the_window_opens_with() {
        let mut opening = layout::opening(None, Platform::current());
        opening.scope = SidebarScope::Everywhere;
        opening.pinned = Some(Form::Dark);
        opening.panes.aside.set_open(false);
        let mut opened = Opening::new().os(Form::Light).opened_as(opening).open();
        for _ in 0..4 {
            opened.rt.frame(0.5);
        }
        let window = &opened.rt.state;
        assert_eq!(
            window.model.sidebar().scope(),
            &SidebarListingScope::Everywhere,
            "the scope"
        );
        assert_eq!(window.pinned(), Some(Form::Dark));
        assert_eq!(
            element(&opened.rt, "window").fill,
            kit(Form::Dark).c.bg_base,
            "the form it paints in under an OS in the other, before a Server answers"
        );
        assert!(!window.panes.aside.is_open(), "the panes");
    }

    #[test]
    fn the_window_opens_under_each_setting_of_visibility() {
        for (sidebar, aside) in [
            (SidebarVisibility::Shown, AsideVisibility::Shown),
            (SidebarVisibility::Shown, AsideVisibility::Hidden),
            (SidebarVisibility::Hidden, AsideVisibility::Shown),
            (SidebarVisibility::Hidden, AsideVisibility::Hidden),
        ] {
            let rt = opened_under(|settings| {
                settings.sidebar.initial_visibility = sidebar;
                settings.aside.initial_visibility = aside;
            });
            assert_eq!(
                showing(&rt),
                (
                    sidebar == SidebarVisibility::Shown,
                    aside == AsideVisibility::Shown
                ),
                "{sidebar:?} and {aside:?}"
            );
        }
    }

    #[test]
    fn the_window_opens_under_each_setting_of_scope() {
        for (setting, scope) in [
            (
                SidebarScope::AllWorkspaces,
                SidebarListingScope::AllWorkspaces,
            ),
            (SidebarScope::Everywhere, SidebarListingScope::Everywhere),
        ] {
            let rt = opened_under(|settings| settings.sidebar.initial_scope = setting);
            assert_eq!(rt.state.model.sidebar().scope(), &scope, "{setting:?}");
        }
        let rt = opened_under(|settings| {
            settings.sidebar.initial_scope = SidebarScope::CurrentWorkspace;
        });
        assert!(
            matches!(
                rt.state.model.sidebar().scope(),
                SidebarListingScope::Workspace(workspace)
                    if workspace.path == crate::testing::absolute_root()
            ),
            "the Workspace the window stands in: {:?}",
            rt.state.model.sidebar().scope()
        );
    }

    #[test]
    fn under_everywhere_the_window_asks_for_this_machines_sessions_again_as_everywhere_asks() {
        use shaman_client_runtime::RuntimeRequest;
        let mut rt = Opening::new().open().rt;
        let (replier, mut replies) = shaman_client_runtime::replies();
        land(&mut rt, crate::start::StartEvent::Running(replier));
        let _ = crate::testing::asked(&mut replies);
        land(&mut rt, answered());
        land(
            &mut rt,
            settings_as(|settings| settings.sidebar.initial_scope = SidebarScope::Everywhere),
        );
        let asks = crate::testing::asked(&mut replies);
        assert!(
            asks.iter().any(|ask| matches!(
                ask,
                crate::run::Ask::Runtime(RuntimeRequest::ListSessions(request))
                    if *request.outlook() == shaman_protocol::Outlook::Local
            )),
            "this machine's Sessions are listed under Everywhere: {asks:?}"
        );
        assert_eq!(
            rt.state.model.sidebar().everywhere_origins(),
            [shaman_protocol::Outlook::Local]
        );
    }

    #[test]
    fn later_settings_leave_the_panes_as_the_reader_left_them() {
        let mut rt = opened_under(|_| {});
        press(&mut rt, "aside-toggle");
        land(
            &mut rt,
            settings_as(|settings| {
                settings.sidebar.initial_visibility = SidebarVisibility::Hidden;
            }),
        );
        settled(&mut rt);
        assert_eq!(showing(&rt), (true, false));
    }

    #[test]
    fn two_windows_in_one_process_each_hold_their_own_outlook_scope_open_session_and_widths() {
        let mut one = drawn(Platform::current(), Form::Light);
        let other = drawn(Platform::current(), Form::Light);
        let dragged = SIDEBAR.opens_at + 40.0;
        one.update(move |window, _| {
            window.panes.sidebar.set_width(dragged);
            window.panes.toggle_aside();
            window
                .model
                .sidebar_mut()
                .choose_scope(SidebarListingScope::Everywhere);
            crate::fixtures::turned(
                window,
                shaman_protocol::Outlook::Remote("studio".to_owned()),
            );
            window.leave_session();
        });
        one.frame(0.0);
        let (one, other) = (&one.state, &other.state);
        assert_eq!(other.panes.sidebar.width(), SIDEBAR.opens_at);
        assert!(other.panes.aside.is_open());
        assert_eq!(
            other.model.sidebar().scope(),
            &SidebarListingScope::AllWorkspaces
        );
        assert_eq!(other.model.outlook(), &shaman_protocol::Outlook::Local);
        assert!(other.model.open().route().is_some());
        assert_eq!(one.panes.sidebar.width(), dragged);
        assert!(!one.panes.aside.is_open());
        assert_ne!(one.model.outlook(), other.model.outlook());
    }

    #[test]
    fn the_window_is_drawn_in_each_form() {
        for os in [Form::Light, Form::Dark] {
            let rt = drawn(Platform::current(), os);
            let window = element(&rt, "window");
            assert_eq!(window.fill, kit(os).c.bg_base, "{os:?}");
        }
    }

    // ---- The form the window paints in ----

    fn kit(form: Form) -> rune_kit::Kit {
        theme::styles(Theme::NEUTRAL, form).kit
    }

    /// A window as it opens under an OS whose form is `os`, once Rune's colour motion has settled.
    fn settled_under(os: Form) -> Opened {
        let mut opened = Opening::new().os(os).open();
        settle(&mut opened.rt);
        opened
    }

    /// Frames until Rune's colour motion has eased whatever changed.
    fn settle(rt: &mut Runtime<Window>) {
        for _ in 0..4 {
            rt.frame(0.5);
        }
    }

    /// The form the window is painted in, by its fill.
    fn painted(rt: &Runtime<Window>) -> Form {
        let fill = element(rt, "window").fill;
        [Form::Light, Form::Dark]
            .into_iter()
            .find(|form| kit(*form).c.bg_base == fill)
            .unwrap_or_else(|| panic!("the window is filled in neither form: {fill:?}"))
    }

    /// `event` landed, and its change eased in.
    fn landed(rt: &mut Runtime<Window>, event: crate::start::StartEvent) {
        land(rt, event);
        settle(rt);
    }

    /// The OS's appearance turned to `os`, as Rune hears it change.
    fn os_turns(rt: &mut Runtime<Window>, os: Form) {
        rt.set_system_dark(os.is_dark());
        settle(rt);
    }

    fn forced(opened: &Opened) -> Vec<Option<Form>> {
        opened
            .recorded
            .forced_or_read
            .borrow()
            .iter()
            .filter_map(|asked| match asked {
                Asked::Forced(form) => Some(*form),
                Asked::Read => None,
            })
            .collect()
    }

    /// Whether the OS's form has been read since the last thing forced on the frame.
    fn read_since_forced(opened: &Opened) -> bool {
        let asked = opened.recorded.forced_or_read.borrow();
        let since = asked
            .iter()
            .rposition(|asked| matches!(asked, Asked::Forced(_)))
            .map_or(0, |at| at + 1);
        asked[since..].contains(&Asked::Read)
    }

    #[test]
    fn with_no_settings_the_window_paints_in_the_oss_form_and_follows_it() {
        for os in [Form::Light, Form::Dark] {
            let mut opened = settled_under(os);
            assert_eq!(painted(&opened.rt), os, "starting");
            pose(&mut opened.rt, "start-failed");
            settle(&mut opened.rt);
            assert_eq!(painted(&opened.rt), os, "failed");
            let other = os.other();
            os_turns(&mut opened.rt, other);
            assert_eq!(painted(&opened.rt), other, "failed, once the OS turns");
            assert_eq!(forced(&opened), [], "nothing is forced without Settings");
        }
    }

    #[test]
    fn a_pinned_form_is_taken_as_the_settings_arrive() {
        let mut opened = settled_under(Form::Light);
        landed(&mut opened.rt, answered());
        assert_eq!(
            painted(&opened.rt),
            Form::Light,
            "the OS's, until the Settings arrive"
        );
        landed(&mut opened.rt, settings(AppearanceMode::Dark));
        assert!(matches!(opened.rt.state.server, ServerStanding::Attached));
        assert_eq!(painted(&opened.rt), Form::Dark);
        assert_eq!(forced(&opened), [Some(Form::Dark)]);
    }

    #[test]
    fn under_system_the_window_follows_the_os_live_and_forces_nothing() {
        let mut opened = settled_under(Form::Light);
        landed(&mut opened.rt, answered());
        landed(&mut opened.rt, settings(AppearanceMode::System));
        assert_eq!(painted(&opened.rt), Form::Light);
        os_turns(&mut opened.rt, Form::Dark);
        assert_eq!(painted(&opened.rt), Form::Dark);
        os_turns(&mut opened.rt, Form::Light);
        assert_eq!(painted(&opened.rt), Form::Light);
        landed(&mut opened.rt, settings(AppearanceMode::System));
        assert_eq!(forced(&opened), [], "system forces nothing");
    }

    #[test]
    fn under_a_pinned_form_the_oss_is_never_read() {
        for (mode, pinned) in [
            (AppearanceMode::Dark, Form::Dark),
            (AppearanceMode::Light, Form::Light),
        ] {
            let mut opened = settled_under(pinned.other());
            landed(&mut opened.rt, answered());
            landed(&mut opened.rt, settings(mode));
            assert_eq!(painted(&opened.rt), pinned, "{mode:?}");
            assert_eq!(forced(&opened), [Some(pinned)], "{mode:?}");
            for os in [pinned, pinned.other()] {
                os_turns(&mut opened.rt, os);
                assert_eq!(
                    painted(&opened.rt),
                    pinned,
                    "{mode:?} under an OS turned {os:?}"
                );
            }
            assert!(!read_since_forced(&opened), "{mode:?} read the OS's form");
            landed(&mut opened.rt, settings(mode));
            assert_eq!(
                forced(&opened),
                [Some(pinned)],
                "the same Settings again force nothing more"
            );
        }
    }

    #[test]
    fn back_from_a_pinned_form_the_override_is_cleared_before_the_os_is_read() {
        let mut opened = settled_under(Form::Light);
        landed(&mut opened.rt, answered());
        landed(&mut opened.rt, settings(AppearanceMode::Dark));
        assert_eq!(painted(&opened.rt), Form::Dark);
        let before = opened.recorded.forced_or_read.borrow().len();
        landed(&mut opened.rt, settings(AppearanceMode::System));
        let asked = opened.recorded.forced_or_read.borrow()[before..].to_vec();
        assert_eq!(
            asked.first(),
            Some(&Asked::Forced(None)),
            "the override is cleared first: {asked:?}"
        );
        assert!(
            asked.contains(&Asked::Read),
            "and the OS's form read after: {asked:?}"
        );
        assert_eq!(painted(&opened.rt), Form::Light);
        // One pinned form to the other forces the other, and reads nothing.
        landed(&mut opened.rt, settings(AppearanceMode::Light));
        landed(&mut opened.rt, settings(AppearanceMode::Dark));
        assert_eq!(
            forced(&opened),
            [Some(Form::Dark), None, Some(Form::Light), Some(Form::Dark)]
        );
        assert!(!read_since_forced(&opened));
        assert_eq!(painted(&opened.rt), Form::Dark);
    }

    #[test]
    fn each_pinned_form_is_a_scene() {
        for (name, pinned) in [("pinned-light", Form::Light), ("pinned-dark", Form::Dark)] {
            for os in [Form::Light, Form::Dark] {
                let mut opened = settled_under(os);
                pose(&mut opened.rt, name);
                settle(&mut opened.rt);
                assert!(find(&opened.rt, "main").is_some(), "{name} is attached");
                assert_eq!(painted(&opened.rt), pinned, "{name} under an OS in {os:?}");
            }
        }
    }
}
