//! Frame rendering: the landing and Session screens, the pickers and overlays,
//! and the shared text and layout helpers they draw with.

use super::text_binding::BindingStyle as _;
use crate::tui::commands::InvokeOn as _;
use std::borrow::Cow;

use super::selection::{SelectionFrame, SelectionSurface, WrappedLine};

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap},
};
use shaman_client_model::checkouts_and_paths::{
    CheckoutStateForm, CheckoutStateLabel, CheckoutStateReading,
};
use shaman_client_model::client::{AgentInView, RowBadge};
use shaman_client_model::completion::COMPLETION_ROWS;
use shaman_client_model::header::SessionHeader;
use shaman_client_model::model_picker::AGENT_UNAVAILABLE;
use shaman_client_model::provider_management::{ManualField, UNVERIFIED_CHECKSUM};
use shaman_client_model::remote_access::{Barred, RemoteAccess};
use shaman_client_model::remotes::THIS_MACHINE;
use shaman_client_model::sidebar::words::{self as sidebar_words, standing_presentation};
use shaman_client_model::status::StatusRole;
use shaman_client_model::subagent_picker::{SubagentPickerRowKind, queued_words};
use shaman_client_model::subagent_place::entry_place;
use shaman_client_model::working::{WorkingState, model_named, working_elapsed};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::{
    protocol::{
        Author, CostTotal, LandingPage, LapsePenalty, ListenerState, MAX_TITLE_CHARS,
        MAX_WORKSPACE_DESCRIPTION_CHARS, ModelAvailability, Origin, PeerGrant, RelayState,
        ServerIdentity, SessionContentWidth, SessionSnapshot, SessionStatus, SessionTimestamp,
        SidebarRowDensity, Way,
    },
    theme::Theme,
};

use super::{
    agent_selection_list::RowLayout,
    approval_posture_picker::PostureRow,
    aside::AsidePresentation,
    attachment_preview::{AttachmentPreviews, AttachmentRows, ReservedStrip},
    commands::{SemanticCommandId, SemanticInvocation},
    completion::CompletionRow,
    completion_details::CompletionDetails,
    composer::{ComposerBindings, Composers, DraftKey},
    composer_menu::ComposerMenuGeometry,
    composer_top::{ComposerTop, ComposerTopLine},
    connect_overlay::ConnectDetails,
    context_overlay::{ContextOverlayView, ContextRow},
    directory_browser::{DirectoryBrowserRow, DirectoryBrowserRowKind},
    drawn_pane::DrawnPane,
    found_machines::{FoundMachine, FoundMachines, MachineState},
    icon_picker,
    identity_modal::{CANCEL, IdentityButtons},
    identity_step::{RenderStep, RequestingOverlay},
    keymap::binding_label,
    list_editor::ListEditorView,
    list_window::WindowEntry,
    manual_form::FormRow,
    model_details::{self, DetailsPane},
    model_options::{ModelOptionChoiceRow, ModelOptionsTarget},
    model_picker::SelectionPart,
    onboarding::OwnServer,
    pair_back::{self, OfferFix, PairBackOption, PickerRow},
    provider_icons::glyph_label,
    registry_browser::{
        Banner as RegistryBanner, BrowserOpening, EntryView as RegistryEntryView,
        InstallState as RegistryInstallState,
    },
    relay_overlay::{ListNote, RelaySurface},
    rename_dialog::RenameGeometry,
    serve_overlay::{
        CandidateWay, LISTENER_FAILED, LISTENER_LOOPBACK, LISTENER_OFF, QrCodeView,
        ServePickerLayout, ServePickerNeeds, TOO_SMALL,
    },
    session_picker::SessionPickerRow,
    setting_details,
    settings_panel::{
        PanelFocus, PanelKeys, PanelLayout, ProviderFocus, RowList, RowOpens, RowWindow,
        SettingRow, TabBar, TabSpan,
    },
    shimmer,
    side_column::{self, SideColumn},
    sidebar::{
        NEW_SESSION, SessionStanding, SidebarEntry, SidebarMenuGeometry, SidebarMenuItem,
        SidebarRow, SidebarScopeEntry, SidebarSelectorView, SidebarShelf, SidebarShowMore,
        SidebarSpan, SidebarTarget, SidebarUnreachable,
    },
    slots::{
        ApplicationNoticeSlotContext, LandingFooterSlotContext, PromptContextSlotContext,
        PromptFooterSlotContext, RenderSlots, RenderedSlot, SessionComposerTopSlotContext,
        SlotPress, SlotText, WorkingIndicatorInterrupt, WorkingIndicatorSlotContext,
        truncate_from_left_to_width, truncate_middle_to_width, truncate_slot_text,
        truncate_to_width,
    },
    spinner,
    state::{
        ClaimState, CommandId, ComposerMode, PointableSpan, QueuedPrompt, SessionInteraction,
        TranscriptViewport, TuiState,
    },
    subagent_place::Separator,
    text_editor::TextEditor,
    text_layout::{TextLayout, draw_row, drawn_character},
    theme_picker::ThemePickerRow,
    transcript::{TranscriptModelNames, TranscriptView, client_error_lines, model_display_name},
    unreachable_reason,
    usage::compact_count,
    visual_preview::ReservedVisual,
    workspace_picker::{WorkspacePickerMenuGeometry, WorkspacePickerRowKind, WorkspaceRow},
    wrapped_text::WrappedText,
};

const NARROW_TERMINAL_WIDTH: u16 = 44;
const MINIMUM_TERMINAL_WIDTH: u16 = 28;
const MINIMUM_TERMINAL_HEIGHT: u16 = 5;
const LANDING_DETAILS_MINIMUM_HEIGHT: u16 = 9;
const SESSION_HEADER_TITLE_GAP: usize = 2;
/// The columns between a Session header's branch and what it says of the
/// Session's work beside it, the most the branch is kept beside that whatever
/// the Title wants, and the fewest it is worth drawing in.
const HEADER_PIECES_GAP: usize = 2;
const HEADER_BRANCH_KEPT: usize = 16;
const HEADER_BRANCH_LEAST: usize = 6;
const LANDING_LOGO: [&str; 7] = [
    "▄▖  ▗█▖  ▗▄",
    "█▙  ▐█▌  ▟█",
    "▐█▖ ▐█▌ ▗█▌    ▄▀▀ █ █ ▄▀▄ █▄ ▄█ ▄▀▄ █▄ █",
    " ▀█▙▟█▙▟█▀      ▀▄ █▀█ █▀█ █ ▀ █ █▀█ █ ▀█",
    "   ▀▜█▛▀       ▀▀  ▀ ▀ ▀ ▀ ▀   ▀ ▀ ▀ ▀  ▀",
    "    ▐█▌",
    "    ▝█▘",
];
/// Nerd Fonts `nf-cod-repo` (Codicons repo).
const NF_COD_REPO: char = '\u{ea62}';
/// Nerd Fonts `nf-fa-folder_tree` (Font Awesome folder tree).
const NF_FA_FOLDER_TREE: char = '\u{ef81}';
const SESSION_HEADER_MINIMUM_HEIGHT: u16 = 8;
/// Rows of air the layout keeps below the Transcript, so its last entry never
/// abuts whatever is docked underneath.
const TRANSCRIPT_BOTTOM_MARGIN: u16 = 1;
/// Columns of air the composer keeps between its border and the Prompt being
/// typed, so text never abuts the box it is written in.
const COMPOSER_TEXT_MARGIN: u16 = 1;
/// The row the Session view's composer footer is drawn on. The shell an
/// opening Session is drawn as holds it empty rather than closing the gap, so
/// the composer stands where hydration will leave it.
const SESSION_FOOTER_HEIGHT: u16 = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResponsiveDetail {
    CoreOnly,
    Secondary,
}

impl ResponsiveDetail {
    fn for_width(width: u16) -> Self {
        if width < NARROW_TERMINAL_WIDTH {
            Self::CoreOnly
        } else {
            Self::Secondary
        }
    }

    fn secondary_only_when(self, visible: bool) -> Self {
        if visible { self } else { Self::CoreOnly }
    }

    fn shows_secondary(self) -> bool {
        self == Self::Secondary
    }
}

mod integrations;
pub(super) mod issues;
mod palette;
pub(super) mod pull_requests;
pub(super) mod rows;
mod serve;
mod update;
mod wsl;

pub(super) fn render_with_slots(
    frame: &mut Frame<'_>,
    state: &TuiState,
    slots: &RenderSlots,
    theme: &Theme,
    truecolor: bool,
) {
    // A named Theme owns the entire canvas. For System and transparent Themes
    // the base uses Reset, so this same fill deliberately exposes the
    // terminal's background instead.
    frame.render_widget(
        Block::default().style(theme.surface.base.patch(theme.text.primary)),
        frame.area(),
    );
    // The settings panel is pointable, and only a frame that drew it can say
    // where. Every frame starts by giving up what the last one recorded, so the
    // geometry a click resolves against is always the one on screen.
    state.selection_frames.borrow_mut().clear();
    state.selection_overlay_area.set(None);
    state.settings_panel.forget_layout();
    // Likewise what `/serve`'s row was last shown saying, which its key answers.
    state.serve_overlay.forget_frame();
    // The Sidebar's own frame record, given up for the same reason: whether it
    // has the keys depends on whether the frame had the columns to draw it.
    state.sidebar.forget_frame();
    // The Aside's too, on the same terms, along with the rows a press
    // resolves against.
    state.aside.forget_frame();
    // The Issues browser's columns and places as well, and whether the
    // Landing showed the issue attached to it.
    state.issues.forget_frame();
    // And those of the work on pull requests.
    state.work.forget_frame();
    // A frame without an editable composer must leave no pointer target.
    state.composer_carets.forget_frame();
    // Strips and visual stills are reserved, covered, and drawn anew by every
    // frame, and a thumbnail's click target is wherever the last frame drew it.
    state.attachment_previews.begin_frame();
    state.visual_previews.begin_frame();
    // The Subagent Picker's rows are pointable, so its record of where they
    // were drawn starts over with the frame as well.
    state.subagent_picker.forget_frame();
    // The Icon Picker's cells are pointable on the same terms, and the header
    // Icon's own span is pointable whether or not the picker is even open —
    // both start over with the frame, so a stale record from a frame that
    // drew neither can never answer a press.
    state.icon_picker.forget_frame();
    state.palette.targets.forget();
    state.palette.area.set(Rect::default());
    state.theme_picker.targets().forget();
    state.model_picker.list().forget_placement();
    state.session_picker.targets().forget();
    state.composer_completion.forget_frame();
    state.transcript_references.forget();
    state.approval_posture_picker.targets().forget();
    state.worktree_picker.targets.forget();
    state.model_options.targets().forget();
    state.questionnaires.forget_frame();
    if let Some(editor) = state.settings_panel.list_editor() {
        editor.targets.forget();
    }
    // The rename dialog's derive button is pointable on the same terms, as is
    // the header Title that opens the dialog.
    state.rename_dialog.forget_frame();
    state.identity_modal.forget_frame();
    *state.header_title_area.borrow_mut() = None;
    // The Workspace Picker's own rows are pointable on the same terms, so its
    // record of where they were drawn starts over with the frame too.
    state.workspace_picker.forget_frame();
    // So are the Directory Browser's rows, and its box the wheel answers over.
    state.directory_browser.forget_frame();
    // Onboarding acts on the Provider or the Icons answer under Row Focus
    // only where a frame drew it, so its record of which it drew starts over
    // with the frame, and a frame too small to draw anything leaves it
    // drawing none.
    state.onboarding.forget_frame();
    *state.header_icon_area.borrow_mut() = None;
    // The Unreachable banner's "Try again" is pointable on the same terms, and
    // is only there on a frame that drew it.
    *state.unreachable_banner_area.borrow_mut() = None;
    // So are the names of the Sidekicks that sent queued Prompts, and
    // whether a Notice could be drawn.
    state.queued_sidekick_names.borrow_mut().clear();
    // The readings that are ways in — beneath the Landing's composer, in the
    // Session header, and in the footers — are pointable on the same terms,
    // and only on a frame that drew them.
    state.pointable_readings.borrow_mut().clear();
    state.notice_presentable.set(false);
    state.connect_overlay.offers().forget_frame();
    // Current-Session animation is likewise a fact about this frame, not the
    // Session in the abstract: its transient tail may have scrolled away. So
    // is the line above the composer, which Usage Metrics or a terminal too
    // small for the Session leaves undrawn.
    state.session_animation_on_screen.set(false);
    state.composer_top_drawn.set(None);
    state.caret.forget_frame();
    if terminal_is_too_small(frame.area()) {
        render_terminal_too_small(frame, theme);
        return;
    }
    // The Usage Metrics view takes over the whole frame, the Sidebar and the
    // Aside included, so nothing it covers is drawn at all. Only the modal
    // for this machine's own Server going away stands over it.
    if state.metrics_view.is_open() {
        super::metrics::render(frame, &state.metrics_view, state.model.remotes(), theme);
        if state.reconnect_overlay_visible() {
            render_reconnect_overlay(frame, theme);
        }
        return;
    }
    // The Issues browser stands in the columns' and the main view's place,
    // and whatever is opened over it is centered on the whole frame.
    if state.model.issues().is_open() {
        let main = render_application_notice(frame, state, frame.area(), slots, theme);
        issues::render_issues(frame, state, main, theme);
        let nothing = RenderedComposer {
            area: Rect::new(main.x, main.bottom(), main.width, 0),
            cursor: None,
            banner: 0,
        };
        render_overlays(frame, state, main, &nothing, theme, truecolor);
        return;
    }
    // The frame is laid out as Sidebar | main view | Aside, the main view's
    // floor outranking both columns and the Aside giving way first. The Aside
    // answers for an open Session, so on the Landing it takes nothing.
    let columns = side_column::lay_out(
        frame.area(),
        Some(state.sidebar.column()),
        state.aside_is_present().then(|| state.aside.column()),
    );
    // Neither column is drawn over the main view, but a strip beneath one
    // would be covered by it all the same.
    for column in [columns.left, columns.right].into_iter().flatten() {
        state.attachment_previews.cover(column);
    }
    if let Some(area) = columns.left {
        render_sidebar(frame, state, area, theme, truecolor);
    }
    if let (Some(area), Some(open)) = (columns.right, state.aside_subject()) {
        state.aside.render(
            frame,
            area,
            &open,
            state.aside_owns_input(),
            AsidePresentation {
                tree: state.model.subagent_tree(),
                theme,
                spinner_frame: state.spinner_frame,
                shimmer: &state.shimmer_clock,
                truecolor,
                now: state.presentation_now(),
                session_now: state.session_now(),
                show_icons: state.settings().appearance.show_icons,
                catalog_names: state.model_picker.catalog_names(),
                places: state.places(),
            },
        );
    }
    let main = columns.main;
    let main = render_application_notice(frame, state, main, slots, theme);
    let composer = if state.model.open().projection().is_some() {
        render_session(frame, state, main, slots, theme, truecolor)
    } else if state.model.open().route().is_some() {
        render_opening_session(frame, state, main, theme, truecolor)
    } else if state.model.provisional().is_some() {
        render_provisional_session(frame, state, main, slots, theme, truecolor)
    } else {
        render_landing(frame, state, main, slots, theme)
    };
    state.composers().highlight_selection(frame.buffer_mut());
    if let Some(surface) = state.composers().selection_frame() {
        state.selection_frames.borrow_mut().push(surface);
    }
    // A Remote that has stopped answering says so on one line directly above
    // the composer, so whatever else stands there stands above it.
    let notice_floor = composer
        .area
        .y
        .saturating_sub(composer.banner)
        .saturating_sub(render_unreachable_banner(
            frame,
            state,
            composer.area,
            theme,
        ));
    let pending_approvals: Vec<_> = state.pending_approvals().collect();
    let pending: Vec<_> = state.pending_questionnaires().collect();
    if let Some(approval) = state.open_approval() {
        let panel = state
            .approvals
            .render(frame, composer.area, approval, theme);
        state.attachment_previews.cover(panel);
    } else if let Some(questionnaire) = state.open_questionnaire() {
        let panel = state.questionnaires.render(
            frame,
            composer.area,
            questionnaire,
            theme,
            (
                pending
                    .iter()
                    .position(|q| q.id == questionnaire.id)
                    .unwrap_or(0)
                    + 1,
                pending.len(),
            ),
        );
        state.attachment_previews.cover(panel);
    } else {
        // Allocate every intervention notice as one stack so a descendant
        // notice cannot paint over the owning Session's controls.
        let mut intervention_notices = Vec::new();
        if let Some(counts) = state.model.subagent_intervention_counts() {
            let pending = match (counts.questionnaires, counts.approvals) {
                (questions, 0) => format!("{questions} subagent questionnaires pending"),
                (0, approvals) => format!("{approvals} subagent approvals pending"),
                (questions, approvals) => {
                    format!(
                        "{questions} subagent questionnaire{} · {approvals} approval{} pending",
                        if questions == 1 { "" } else { "s" },
                        if approvals == 1 { "" } else { "s" },
                    )
                }
            };
            intervention_notices.push(format!("{pending} · ↓ browse subagents"));
        }
        // Those only shown say so, and name no key: there is none to answer
        // them by.
        if let Some(shown) = state.read_only_interventions() {
            for (kind, count) in [
                ("Approval", shown.approvals),
                ("Questionnaire", shown.questionnaires),
            ] {
                if count > 0 {
                    intervention_notices.push(format!("{kind} pending ({count}) · read-only"));
                }
            }
        }
        if !pending_approvals.is_empty() {
            intervention_notices.push(format!(
                "Approval pending ({}) · Ctrl+Y decide",
                pending_approvals.len()
            ));
        }
        if !pending.is_empty() {
            intervention_notices.push(format!(
                "Questionnaire pending ({}) · Ctrl+Q answer",
                pending.len()
            ));
        }
        let available_rows = usize::from(notice_floor.saturating_sub(frame.area().y));
        let first_visible = intervention_notices.len().saturating_sub(available_rows);
        let visible = &intervention_notices[first_visible..];
        let first_y = notice_floor.saturating_sub(visible.len() as u16);
        for (offset, notice) in visible.iter().enumerate() {
            let row = Rect::new(
                composer.area.x,
                first_y.saturating_add(offset as u16),
                composer.area.width,
                1,
            );
            state.attachment_previews.cover(row);
            frame.render_widget(
                Paragraph::new(notice.as_str()).style(theme.feedback.warning),
                row,
            );
        }
    }
    if state.composer_completion.is_visible() && !state.reconnect_overlay_visible() {
        render_composer_completion(frame, state, composer.area, theme);
    } else if let Some((position, reference)) = state.hovered_reference() {
        let words = super::text_binding::reference_description(&reference);
        let width = u16::try_from(words.width())
            .unwrap_or(u16::MAX)
            .min(main.width);
        let x = position.x.min(main.right().saturating_sub(width));
        let y = if position.y > main.y {
            position.y - 1
        } else {
            position.y.saturating_add(1)
        };
        let area = Rect::new(x, y, width, 1).intersection(main);
        clear_over(frame, state, area);
        frame.render_widget(
            Paragraph::new(truncate_to_width(&words, usize::from(width)))
                .style(theme.surface.elevated.patch(theme.accent.primary)),
            area,
        );
    }
    render_overlays(frame, state, main, &composer, theme, truecolor);
}

/// Draws whatever the reader opened over the main view, which `main` is, the
/// composer standing as `composer` says, and the marks a selection leaves:
/// the last of a frame.
fn render_overlays(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    composer: &RenderedComposer,
    theme: &Theme,
    truecolor: bool,
) {
    if state.model.work().is_open() && !state.reconnect_overlay_visible() {
        pull_requests::render_work(frame, state, main, theme);
    }
    // The Subagent Picker docks over the composer the way the completion list
    // does: it belongs to the composer's place on screen, not to the main
    // view's center.
    if state.subagent_picker.is_open() && !state.reconnect_overlay_visible() {
        render_subagent_picker(frame, state, composer.area, theme);
    }
    // The Sidebar's own context menu, drawn over the column and whatever of
    // the main view it runs into, because it stands in front of the row it was
    // opened on.
    if !state.reconnect_overlay_visible() {
        render_sidebar_menu(frame, state, theme);
        // The composer's own menu, in front of the draft it was opened on.
        render_composer_menu(frame, state, theme);
    }
    // Every overlay is centered on the main view rather than the whole frame:
    // the Sidebar sits beside them and is neither opened over nor obscured.
    if state.session_picker.is_open() && !state.reconnect_overlay_visible() {
        render_session_picker(frame, state, main, theme);
    }
    if state.model.workspace_picker().is_open() && !state.reconnect_overlay_visible() {
        render_workspace_picker(frame, state, main, theme);
        // A row's own context menu stands in front of the picker it was
        // opened on, the same way the Sidebar's own menu stands in front of
        // its column — drawn after it so it wins the selection frame
        // `top_selection_overlay` already expects while it is up.
        if state.workspace_picker.menu_is_open() {
            render_workspace_picker_menu(frame, state, theme);
        }
        if state.model.workspace_picker().description_editor_is_open() {
            render_workspace_description_editor(frame, state, main, theme);
        }
    }
    // A question the browser's choice led to stands in its place until it is
    // answered or taken back.
    if state.model.directory_browser().is_open()
        && !state.model.directory_browser().opened_from_list_editor()
        && !state.model.directory_browser().opened_from_onboarding()
        && !state.model.worktree_picker().asks_which()
        && !state.reconnect_overlay_visible()
    {
        render_directory_browser(frame, state, main, theme);
    }
    if state.model.worktree_picker().open && !state.reconnect_overlay_visible() {
        render_worktree_picker(frame, state, main, theme);
    }
    if state.settings_panel.is_open() && !state.reconnect_overlay_visible() {
        render_settings_panel(frame, state, main, theme);
        if state.settings_panel.numeric_editor().is_some() {
            render_numeric_editor(frame, state, main, theme);
        }
        if state.settings_panel.list_editor_is_open() {
            render_list_editor(frame, state, main, theme);
        }
        if let Some(editor) = state.settings_panel.text_editor() {
            render_text_editor(frame, state, editor, main, theme);
        }
        if state.manual_form.is_open() {
            render_manual_form(frame, state, main, theme);
        }
        if state.registry_browser.opening() == Some(BrowserOpening::Settings) {
            render_registry_browser(frame, state, main, theme);
        }
        // Opened from the list editor, the browser stands over it.
        if state.model.directory_browser().opened_from_list_editor() {
            render_directory_browser(frame, state, main, theme);
        }
    }
    // Onboarding stands over the settings panel and whatever view is open,
    // and beneath the choice pickers one of its steps may open over it.
    if state.onboarding.is_open() && !state.reconnect_overlay_visible() {
        render_onboarding(frame, state, main, theme);
        // Opened from the Workspace Roots step, the browser stands over it.
        if state.model.directory_browser().opened_from_onboarding() {
            render_directory_browser(frame, state, main, theme);
        }
        if state.registry_browser.opening() == Some(BrowserOpening::Onboarding) {
            render_registry_browser(frame, state, main, theme);
        }
    }
    // Choice pickers can be opened by a settings row, so they are drawn over
    // the panel that asked and take the reader's answer first.
    if state.model_options.is_open() && !state.reconnect_overlay_visible() {
        render_model_options(frame, state, main, theme);
    }
    if state.model_picker.is_open() && !state.reconnect_overlay_visible() {
        render_model_picker(frame, state, main, theme);
    }
    if state.approval_posture_picker.is_open() && !state.reconnect_overlay_visible() {
        render_approval_posture_picker(frame, state, main, theme);
    }
    if state.theme_picker.is_open() && !state.reconnect_overlay_visible() {
        render_theme_picker(frame, state, main, theme);
    }
    if state.serve_overlay.is_open() && !state.reconnect_overlay_visible() {
        render_serve_overlay(frame, state, main, theme);
    }
    if state.context_overlay.is_open() && !state.reconnect_overlay_visible() {
        render_context_overlay(frame, state, main, theme);
    }
    if state.connect_overlay.is_open() && !state.reconnect_overlay_visible() {
        render_connect_overlay(frame, state, main, theme);
    }
    if state.relay_overlay.is_open() && !state.reconnect_overlay_visible() {
        render_relay_overlay(frame, state, main, theme);
    }
    // `/update` may be opened from the settings panel, and stands over it as
    // over everything else the reader opened.
    if state.update.is_open() && !state.reconnect_overlay_visible() {
        update::render_inspector(frame, state, main, theme);
    }
    if state.wsl_is_open() && !state.reconnect_overlay_visible() {
        wsl::render_wsl_overlay(frame, state, main, theme);
    }
    // Drawn last among the overlays, so it stands over every one of them —
    // matching how [`TuiState::top_selection_overlay`] and `handle_click`
    // already answer for it first.
    if state.icon_picker.is_open() && !state.reconnect_overlay_visible() {
        render_icon_picker(frame, state, main, theme);
    }
    // The rename dialog stands over even the Icon Picker, as
    // `top_selection_overlay` and `handle_click` answer for it first.
    if state.rename_dialog.is_open() && !state.reconnect_overlay_visible() {
        render_rename_dialog(frame, state, main, theme, truecolor);
    }
    // The identity modal stands over every overlay, the one whose use of the
    // identity key it interrupted among them, as `top_selection_overlay`
    // answers for it first.
    if state.identity_modal.is_open() && !state.reconnect_overlay_visible() {
        render_identity_modal(frame, state, main, theme);
    }
    if state.reconnect_overlay_visible() {
        state.selection_frames.borrow_mut().clear();
        // The modal dims the whole frame, so it covers every strip.
        state.attachment_previews.cover(frame.area());
        render_reconnect_overlay(frame, theme);
    } else if state.palette_visible() && state.model.update().applying_overlay().is_none() {
        palette::render(frame, state, theme);
    } else if !state.session_picker.is_open()
        && !state.model.workspace_picker().is_open()
        && !state.model.directory_browser().is_open()
        && !state.model_picker.is_open()
        && !state.approval_posture_picker.is_open()
        && !state.theme_picker.is_open()
        && !state.model_options.is_open()
        && !state.onboarding.is_open()
        && !state.settings_panel.is_open()
        && !state.serve_overlay.is_open()
        && !state.context_overlay.is_open()
        && !state.connect_overlay.is_open()
        && !state.relay_overlay.is_open()
        && !state.sidebar.menu_is_open()
        && !state.composer_menu.is_open()
        && !state.subagent_picker.is_open()
        && !state.icon_picker.is_open()
        && !state.rename_dialog.is_open()
        && !state.identity_modal.is_open()
        && !state.update.is_open()
        && !state.wsl_is_open()
        && !state.model.work().is_open()
        && state.model.update().applying_overlay().is_none()
        && state.composer_focused()
        && matches!(state.model.composer_mode(), ComposerMode::Draft)
        // The frame may have drawn no composer at all — a Subagent's Session
        // stands one down — and then there is no caret to place.
        && let Some(caret) = composer.cursor
    {
        // The terminal's own cursor is never shown (ADR 0075), but it is
        // still parked where the caret is: an input method composes at it.
        // The caret itself is drawn over the finished frame, by
        // `Application::render_caret`.
        frame.set_cursor_position(caret);
        state.caret.place(caret);
    }
    // An apply covers the whole frame until the TUI hands over or is told
    // of a rollback.
    update::render_applying(frame, state, theme);
    if let Some(selection) = state.text_selection.get()
        && selection.surface != SelectionSurface::Transcript
    {
        if let Some(surface) = state.selection_frames.borrow().iter().find(|surface| {
            surface.surface == selection.surface && surface.epoch() == selection.epoch
        }) {
            surface.highlight(selection, frame.buffer_mut());
        } else {
            state.text_selection.set(None);
        }
    }
    // Last, over everything else the frame drew: a thumbnail or visual still
    // goes only where nothing else did, since a cell written over an image
    // corrupts it.
    state.attachment_previews.draw(frame.buffer_mut(), theme);
    state
        .visual_previews
        .draw(frame.buffer_mut(), &state.attachment_previews.covers());
}

/// Draws configuration and runtime fallback Notices above whichever view is
/// open. A Notice must stay visible until the reader has had a frame in which
/// to see it; keeping it outside the route renderers prevents a Session from
/// hiding a Theme fallback that arrived with a settings snapshot.
fn render_application_notice(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    slots: &RenderSlots,
    theme: &Theme,
) -> Rect {
    let inset = horizontal_padding(area.width);
    let width = area.width.saturating_sub(inset.saturating_mul(2));
    // A frame that comes this far has a row a Notice would take.
    state.notice_presentable.set(width > 0 && area.height > 1);
    let text = state
        .application_notice()
        .map(|notice| notice.text(width))
        .unwrap_or_default();
    let notice = slots.application_notice(&ApplicationNoticeSlotContext {
        width,
        notice: state.application_notice().map(|notice| {
            notice.mark_shown();
            SlotText::new(text.clone(), notice.style(theme))
        }),
    });
    let [notice_area, main] =
        Layout::vertical([Constraint::Length(notice.height()), Constraint::Min(1)]).areas(area);
    let notice_area = horizontally_inset(notice_area, inset);
    *state.relay_notice_area.borrow_mut() = state
        .application_notice()
        .and_then(|shown| relay_notice_affordance(shown, &text, &notice, notice_area));
    render_slot(frame, notice_area, notice, theme);
    main
}

/// Where the Notice's pointer at logging in at a Relay stands on screen, and
/// what a press there invokes: the login at that Relay, or the Relay list
/// where the Notice names more than one. Found on the line the Notice drew
/// itself, wherever an extension placed that line; nothing is answered where
/// one replaced it.
fn relay_notice_affordance(
    shown: &super::notice::Notice,
    text: &str,
    slot: &RenderedSlot<Line<'static>>,
    area: Rect,
) -> Option<(PointableSpan, SemanticInvocation)> {
    let invocation = match shown.relays_needing_login().as_slice() {
        [] => return None,
        [address] => SemanticCommandId::RelayLogin.on_relay((*address).to_owned()),
        _ => SemanticCommandId::RelayOpen.into(),
    };
    let line = slot
        .content
        .iter()
        .position(|line| line.to_string() == text)?;
    let row = area
        .y
        .saturating_add(u16::try_from(slot.failures.len() + line).ok()?);
    let before = text.rfind(super::notice::RELAY_LOGIN_POINTER)?;
    let start = area
        .x
        .saturating_add(u16::try_from(text[..before].width()).ok()?);
    let end = start.saturating_add(u16::try_from(super::notice::RELAY_LOGIN_POINTER.width()).ok()?);
    (row < area.bottom() && end <= area.right())
        .then(|| (PointableSpan::new(row, start..end), invocation))
}

fn render_connect_overlay(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let overlay = &state.connect_overlay;
    overlay.wsl_shortcut_target.forget();
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(88),
        main.height
            .saturating_sub(2)
            .min(if state.model.invite_review().is_some() {
                38
            } else {
                22
            }),
    );
    let editor = &state.model.access_reading().editor;
    if let Some(edit) = editor.draft() {
        let lines = vec![
            Line::raw(format!("Local name: {}▏", edit.name)),
            Line::raw(format!(
                "Icon: {} · ← → choose",
                edit.icon.as_deref().unwrap_or("Default")
            )),
            Line::styled(
                editor.error().unwrap_or_default().to_owned(),
                theme.feedback.warning,
            ),
            Line::raw(if editor.busy() {
                "Saving… · Esc close"
            } else {
                "Enter save · Esc cancel"
            }),
        ];
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Edit remote ",
            theme,
        );
        return;
    }
    if (state
        .model
        .identity_step
        .is_open_for(RequestingOverlay::Pair)
        || state
            .model
            .identity_step
            .is_open_for(RequestingOverlay::Connect))
        && let Some(lines) = state
            .model
            .identity_step
            .render_lines(area.width.saturating_sub(2), theme)
    {
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        return;
    }
    let step_notice = state
        .identity_step_notice
        .as_ref()
        .filter(|(owner, _, _)| {
            matches!(owner, RequestingOverlay::Pair | RequestingOverlay::Connect)
        })
        .map(|(_, text, warning)| {
            wrapped_lines(
                text,
                area.width.saturating_sub(2),
                if *warning {
                    theme.feedback.warning
                } else {
                    theme.feedback.success
                },
            )
        })
        .unwrap_or_else(|| {
            if state.model.identity_absent() {
                wrapped_lines(
                    shaman_client_model::identity_copy::NO_IDENTITY_CREATED_YET,
                    area.width.saturating_sub(2),
                    theme.text.subdued,
                )
            } else {
                vec![]
            }
        });
    if let Some((message, keys)) = state
        .model
        .retarget_warning()
        .map(|warning| {
            (
                warning,
                "Enter to continue with the invite’s machine · Esc back".to_owned(),
            )
        })
        .or_else(|| {
            state.model.invite_login_text().map(|message| {
                let action = state
                    .model
                    .invite_login_action()
                    .map(|a| format!("Enter · {a} · "))
                    .unwrap_or_default();
                let shortcuts = if state.model.invite_login_display().is_some() {
                    "o open browser · a copy website · c copy code · "
                } else {
                    ""
                };
                (message, format!("{action}{shortcuts}Esc back"))
            })
        })
    {
        let width = area.width.saturating_sub(2);
        let mut lines = wrapped_lines(&message, width, theme.text.primary);
        if let Some(d) = state.model.invite_login_display()
            && state
                .model
                .access_reading()
                .entries
                .browser_failed(d.login.attempt)
        {
            lines.extend(wrapped_lines(
                shaman_client_model::relays::BROWSER_FAILED,
                width,
                theme.feedback.error,
            ));
        }
        lines.extend(wrapped_lines(&keys, width, theme.text.subdued));
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Pair ",
            theme,
        );
        return;
    }
    if let Some(label) = overlay.loading_label() {
        let mut lines = step_notice;
        lines.extend(wrapped_lines(
            label,
            area.width.saturating_sub(2),
            theme.text.subdued,
        ));
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        return;
    }
    if let Some((invite, error)) = overlay.invite_entry() {
        let on_windows = state.platform == shaman_client_model::chord::Platform::Windows;
        let (mut lines, wsl_shortcut_row) =
            invite_entry_lines(state, invite, error, area, on_windows, theme);
        let notice_len = step_notice.len();
        if notice_len > 0 {
            let mut combined = step_notice;
            combined.extend(lines);
            lines = combined;
        }
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        if let Some(row) = wsl_shortcut_row.map(|row| row + notice_len) {
            let inner = Rect::new(
                area.x.saturating_add(1),
                area.y.saturating_add(1),
                area.width.saturating_sub(2),
                area.height.saturating_sub(2),
            );
            if let Ok(offset) = u16::try_from(row)
                && let Some(y) = inner.y.checked_add(offset)
                && y < inner.bottom()
            {
                overlay.wsl_shortcut_target.record_row(inner, y, ());
            }
        }
        return;
    }
    if let Some(interactive) = overlay.interactive() {
        let width = area.width.saturating_sub(2);
        use crate::tui::interactive_pairing::RenderExchange;
        let lines = interactive.render_lines(state.interactive_now(), width, theme);
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        return;
    }
    if let Some(shaman_client_model::invite::Review::Ready {
        preview,
        selected,
        name,
        editing_name,
        ..
    }) = state.model.invite_review()
    {
        let content_width = area.width.saturating_sub(2);
        let room = usize::from(area.height.saturating_sub(2)).saturating_sub(1);
        let mut body = step_notice;
        body.push(Line::styled("Fingerprint", theme.text.subdued));
        body.extend(wrapped_lines(
            &preview.fingerprint,
            content_width,
            theme.text.primary,
        ));
        let caret = if *editing_name { "▏" } else { "" };
        body.extend(wrapped_lines(
            &format!("Local name: {name}{caret}"),
            content_width,
            theme.text.primary,
        ));
        for line in state.model.review_lines() {
            body.extend(wrapped_lines(&line, content_width, theme.text.primary));
        }
        body.extend(wrapped_lines(
            "Tab name or way · Shift+↑↓ reorder · Ctrl+R restore",
            content_width,
            theme.text.subdued,
        ));
        // Where the Server will connect, Relays among them, each whole and
        // saying how this Server stands there — and a login it would be
        // asked for first.
        body.push(Line::styled("Reached by", theme.text.subdued));
        let mut needs_login = false;
        for (index, way) in preview.ways.iter().enumerate() {
            let held = if let Way::Relay(address) = way {
                state.relay_overlay.held_state(address)
            } else {
                None
            };
            let way = state.model.invite_way(
                way,
                state.platform == shaman_client_model::chord::Platform::Windows,
                held,
            );
            needs_login |= way.needs_login;
            body.extend(way_lines(
                if !*editing_name && *selected == index {
                    "› "
                } else {
                    ""
                },
                &way.address,
                way.status,
                content_width,
                theme.text.primary,
            ));
        }
        if needs_login {
            body.extend(wrapped_lines(
                "To pair through a relay that needs a login, this server logs in there first",
                content_width,
                theme.text.subdued,
            ));
        }
        let mut lines = vec![Line::styled(
            "Confirm serving server",
            theme.text.primary.add_modifier(Modifier::BOLD),
        )];
        // Nothing an Invite offers is left out before it is trusted: what
        // the box cannot hold scrolls, and says where more of it is.
        let keys = wrapped_lines(
            if *editing_name {
                "Enter verify · Tab ways · Esc cancel"
            } else {
                "Enter verify · y copy fingerprint · Esc cancel"
            },
            content_width,
            theme.text.subdued,
        );
        if body.len() + keys.len() <= room {
            lines.extend(body);
            lines.extend(keys);
        } else {
            let keys = wrapped_lines(
                if *editing_name {
                    "↑↓ scroll · Enter verify · Tab ways · Esc cancel"
                } else {
                    "↑↓ scroll · Enter verify · y copy fingerprint · Esc cancel"
                },
                content_width,
                theme.text.subdued,
            );
            let visible = room.saturating_sub(keys.len() + 1);
            let shown = overlay
                .preview_window()
                .settle_rows(body.len(), visible, None);
            let more = match (shown.start > 0, shown.end < body.len()) {
                (false, true) => "↓ more below",
                (true, false) => "↑ more above",
                (true, true) => "↑↓ more above and below",
                (false, false) => "",
            };
            let showing = shown.len();
            lines.extend(body.into_iter().skip(shown.start).take(showing));
            lines.resize(1 + visible, Line::default());
            lines.push(Line::styled(more, theme.text.subdued));
            lines.extend(keys);
        }
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        return;
    }
    if let Some(details) = overlay.details() {
        let content_width = area.width.saturating_sub(2);
        let mut lines = vec![Line::styled(
            "Configure remote",
            theme.text.primary.add_modifier(Modifier::BOLD),
        )];
        lines.push(Line::styled("Remote name", theme.text.subdued));
        lines.push(Line::styled(
            format!("> {}", details.name),
            if details.name_focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ));
        if let Some(prepared) = details.prepared {
            for line in state.model.verification_lines(details.name) {
                lines.extend(wrapped_lines(&line, content_width, theme.text.primary));
            }
            let review = shaman_client_model::paired_peers::PairingPreparationReview::of(
                prepared,
                details.name,
            );
            let share_mark = if details.network_sharing { "x" } else { " " };
            if details.error.is_some() {
                lines.extend(wrapped_lines(
                    &format!("{} · [{share_mark}] Share (s)", review.proposed_read_access),
                    content_width,
                    theme.text.primary,
                ));
            } else {
                let local_line = if review.supports_review {
                    format!(
                        "[{share_mark}] {} (s to toggle)",
                        review.local_sharing_label
                    )
                } else {
                    format!("[ ] {}", review.local_sharing_label)
                };
                lines.extend(wrapped_lines(
                    &format!(
                        "{} · {}",
                        review.proposed_read_access, review.other_sharing_line
                    ),
                    content_width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    &local_line,
                    content_width,
                    theme.text.primary,
                ));
                if let Some(retained) = &review.retained_note {
                    lines.extend(wrapped_lines(
                        retained,
                        content_width,
                        theme.feedback.warning,
                    ));
                }
                lines.extend(wrapped_lines(
                    review.cancellation_note,
                    content_width,
                    theme.text.subdued,
                ));
            }
            if details.pair_back.chosen() && review.supports_review {
                let pb_read = if details.pair_back_network_read {
                    "x"
                } else {
                    " "
                };
                let pb_share = if details.pair_back_network_sharing {
                    "x"
                } else {
                    " "
                };
                lines.extend(wrapped_lines(
                    &format!(
                        "Reverse offer: [{pb_read}] Read network observations (r) · [{pb_share}] Share connection details (p)"
                    ),
                    content_width,
                    theme.text.primary,
                ));
            }
        }
        lines.push(Line::styled("Address priority", theme.text.subdued));
        // Why the redemption was refused — or what has changed since — and
        // the keys are laid out first, wrapped whole, so the ways are given
        // only the Rows they leave; the ways keep at least the one the keys
        // are on, and a refusal longer than the rest scrolls.
        let failure = state.model.verification_error().or(details.error);
        let said = match failure {
            Some(error) => wrapped_lines(error, content_width, theme.feedback.error),
            None => step_notice,
        };
        let option = state.pair_back_option();
        let keys = wrapped_lines(
            &pair_back_keys(
                &details,
                &option,
                state.model.pair_label() == Some("Pair again"),
                state.model.pairing().needs_save(),
            ),
            content_width,
            theme.text.subdued,
        );
        let offered = pair_back_lines(&details, &option, content_width, theme);
        let capacity = usize::from(area.height.saturating_sub(2))
            .saturating_sub(lines.len() + keys.len() + offered.len());
        // What the key opens is shown whole before it acts, and a frame with no
        // room for that says so, with nothing else in its way.
        let statement_due = details.pair_back_focused
            && matches!(
                &option,
                PairBackOption::Withheld { fix: Some(fix), .. } if fix.statement().is_some()
            );
        let least_of_the_ways = details.ways.get(details.selected).map_or(0, |_| 1);
        if statement_due && capacity < least_of_the_ways {
            lines.truncate(1);
            lines.extend(wrapped_lines(
                pair_back::TOO_SMALL,
                content_width,
                theme.feedback.warning,
            ));
            lines.extend(keys);
            render_overlay_box(
                frame,
                state,
                SelectionSurface::Connect,
                area,
                lines,
                " Connect ",
                theme,
            );
            return;
        }
        let groups = details
            .ways
            .iter()
            .enumerate()
            .map(|(index, way)| {
                let selected = index == details.selected;
                way_lines(
                    &format!("{}{}. ", if selected { "› " } else { "  " }, index + 1),
                    &way.to_string(),
                    None,
                    content_width,
                    selection_style(selected, details.ways_focused, theme)
                        .unwrap_or(theme.text.primary),
                )
            })
            .collect::<Vec<_>>();
        let least = groups.get(details.selected).map_or(0, Vec::len);
        // The key that opens something acts only where the frame showed all
        // the option says of that: the ways leave it room, or it cannot be sure.
        if least <= capacity {
            overlay.offers().drew_statement();
        }
        let (way_capacity, said) = if said.len() + least <= capacity {
            (capacity - said.len(), said)
        } else {
            let visible = capacity.saturating_sub(least + 1);
            let shown = overlay
                .refusal_window()
                .settle_rows(said.len(), visible, None);
            let mut window = said
                .into_iter()
                .skip(shown.start)
                .take(shown.len())
                .collect::<Vec<_>>();
            window.push(Line::styled("PgUp/PgDn for the rest", theme.text.subdued));
            (least, window)
        };
        let entries = groups
            .iter()
            .map(|group| WindowEntry::focusable(group.len()))
            .collect::<Vec<_>>();
        let shown = overlay
            .ways_window()
            .settle(&entries, way_capacity, Some(details.selected));
        lines.extend(
            groups
                .into_iter()
                .skip(shown.start)
                .take(shown.len())
                .flatten()
                .take(way_capacity),
        );
        lines.extend(offered);
        lines.extend(said);
        lines.extend(keys);
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        return;
    }
    if let Some(accepting) = overlay.accepting() {
        let (offer, name, error) = (accepting.offer(), accepting.name(), accepting.error());
        let review = accepting.review();
        let content_width = area.width.saturating_sub(2);
        let mut lines = vec![Line::styled(
            format!(
                "Reach {} from this machine?",
                pair_back::said_name(&offer.peer)
            ),
            theme.text.primary.add_modifier(Modifier::BOLD),
        )];
        lines.push(Line::styled("Fingerprint", theme.text.subdued));
        lines.extend(wrapped_lines(
            &offer.fingerprint,
            content_width,
            theme.text.primary,
        ));
        lines.extend(wrapped_lines(
            &shaman_client_model::access::held_detail(offer).join(". "),
            content_width,
            theme.text.subdued,
        ));
        lines.extend(wrapped_lines(
            &review.terms(),
            content_width,
            theme.text.primary,
        ));
        if let Some(legacy_note) = &review.legacy_note {
            lines.extend(wrapped_lines(
                legacy_note,
                content_width,
                theme.feedback.warning,
            ));
        } else if offer.answer.is_none() {
            let share_mark = if accepting.network_sharing() {
                "x"
            } else {
                " "
            };
            lines.extend(wrapped_lines(
                &format!(
                    "[{share_mark}] {} (Tab to toggle)",
                    review.local_sharing_label
                ),
                content_width,
                theme.text.primary,
            ));
        }
        lines.push(Line::styled("Remote name", theme.text.subdued));
        lines.push(Line::styled(format!("> {name}"), theme.selection.focused));
        if let Some(error) = error {
            lines.extend(wrapped_lines(error, content_width, theme.feedback.error));
        }
        let accept_keys = if offer.answer.is_some() {
            "Enter save name · Esc back"
        } else if review.supports_review {
            "Tab toggle sharing · Enter accept · Esc back"
        } else {
            "Enter accept · Esc back"
        };
        lines.extend(wrapped_lines(
            accept_keys,
            content_width,
            theme.text.subdued,
        ));
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Connect,
            area,
            lines,
            " Connect ",
            theme,
        );
        return;
    }
    let mut lines = vec![Line::styled(
        "Begin on",
        theme.text.primary.add_modifier(Modifier::BOLD),
    )];
    let content_width = area.width.saturating_sub(2);
    let note = editor
        .notice()
        .map(|text| (text, true))
        .or_else(|| overlay.picker_note())
        .map_or_else(Vec::new, |(note, failed)| {
            note.lines()
                .flat_map(|part| {
                    wrapped_lines(
                        part,
                        content_width,
                        if failed {
                            theme.feedback.error
                        } else {
                            theme.text.subdued
                        },
                    )
                })
                .collect()
        });
    let note_rows = note.len();
    // Why the selected Remote cannot be reached, where it says more than its
    // row has room for, is laid out first, wrapped whole, so the list is given
    // only the Rows it and the keys beneath leave it.
    let detail = overlay.selected_detail().map_or_else(Vec::new, |detail| {
        TextLayout::new(&detail, area.width.saturating_sub(2))
            .rows()
            .map(|row| Line::styled(row.text.to_owned(), theme.feedback.warning))
            .collect::<Vec<_>>()
    });
    // So are the Relays it Serves through, each whole, for a hidden host
    // would hide where the Server connects, and saying how this Server
    // stands there: one it holds no entry for is listed and never used.
    let relays = overlay.selected_relays();
    let mut through = Vec::new();
    if !relays.is_empty() {
        through.push(Line::styled("Relays it serves through", theme.text.subdued));
    }
    for address in relays {
        let standing = match state.relay_overlay.held_state(address) {
            Some(RelayState::LoggedIn) => "logged in",
            Some(RelayState::Unreachable) => "Unreachable",
            Some(RelayState::LoginNeeded) => "login needed",
            None => "not added here, so not used",
        };
        through.extend(way_lines(
            "  ",
            address,
            Some(standing),
            area.width.saturating_sub(2),
            theme.text.primary,
        ));
    }
    let now = SessionTimestamp::now();
    let selected_row = overlay.selected_row();
    let said_of_offer = match selected_row {
        Some(PickerRow::Offer(offer)) => shaman_client_model::access::held_detail(offer),
        Some(PickerRow::Remote(remote)) => overlay
            .offers()
            .made_to(&remote.name)
            .map(|offer| {
                if overlay.withdrawing == Some(offer.id) {
                    vec![shaman_client_model::access::withdraw_effects(&offer.remote)]
                } else {
                    shaman_client_model::access::made_detail(offer, now)
                }
            })
            .unwrap_or_default(),
        Some(PickerRow::Local) | None => Vec::new(),
    };
    let offer_detail = said_of_offer
        .iter()
        .flat_map(|said| wrapped_lines(said, area.width.saturating_sub(2), theme.text.subdued))
        .collect::<Vec<_>>();
    let remote_identity_detail = if state.connect_remote_details_open
        && let Some(PickerRow::Remote(remote)) = selected_row
    {
        let content_width = area.width.saturating_sub(2);
        let known = state.model.remotes().named(&remote.name).unwrap_or(remote);
        let presented_access = shaman_client_model::connectivity::PresentedAccess::of(known);
        let mut details = vec![Line::styled(
            format!("Remote details · {}", remote.name),
            theme.text.primary.add_modifier(Modifier::BOLD),
        )];
        details.extend(wrapped_lines(
            &format!(
                "Connection: {} · Access: {}",
                overlay.status_label(&remote.name),
                presented_access.label
            ),
            content_width,
            theme.text.primary,
        ));
        if let Some(remedy) = presented_access.remedy {
            details.extend(wrapped_lines(
                &remedy,
                content_width,
                theme.feedback.warning,
            ));
        }
        if overlay.is_wrong_pin(&remote.name) {
            details.extend(wrapped_lines(
                shaman_client_model::connectivity::WRONG_PIN_ATTEMPT_MESSAGE,
                content_width,
                theme.feedback.warning,
            ));
        }
        let browsing_state = if remote.status == shaman_protocol::RemoteStatus::Revoked {
            shaman_client_model::connectivity::BrowsingDiscoveryState::Idle
        } else {
            shaman_client_model::connectivity::BrowsingDiscoveryState::Browsing
        };
        let mut passive = shaman_client_model::connectivity::PassiveRemoteDetails::from_local(
            known,
            browsing_state,
            Vec::new(),
            None,
            state.model.access_reading().is_checking(&remote.name),
        );
        if let Some(obs) = state.remote_connectivity.get(&remote.name) {
            passive = passive.with_observation(obs);
        }
        let carrying_text = passive
            .selected_work_path
            .map_or("Idle", |path| path.label());
        details.extend(wrapped_lines(
            &format!("Carrying: {carrying_text}"),
            content_width,
            theme.text.primary,
        ));
        if !passive.connections.is_empty() {
            let conn_labels: Vec<String> = passive
                .connections
                .iter()
                .map(shaman_protocol::ActiveConnectionDetail::label)
                .collect();
            details.extend(wrapped_lines(
                &format!("Active connections: {}", conn_labels.join(", ")),
                content_width,
                theme.text.subdued,
            ));
        }
        if let Some(backup) = passive.validated_backup_label() {
            details.extend(wrapped_lines(
                &format!("Validated backup: {backup}"),
                content_width,
                theme.text.subdued,
            ));
        }
        if !passive.attempts.is_empty() {
            let attempt_labels: Vec<&str> =
                passive.attempts.iter().map(|a| a.label.as_str()).collect();
            details.extend(wrapped_lines(
                &format!("Attempts: {}", attempt_labels.join(", ")),
                content_width,
                theme.text.subdued,
            ));
        }
        if let Some(age) = &passive.last_check_age {
            details.extend(wrapped_lines(age, content_width, theme.text.subdued));
            for line in passive.check_lines() {
                details.extend(wrapped_lines(&line, content_width, theme.text.subdued));
            }
        }
        if let Some(note) = &passive.diagnostic_note {
            details.extend(wrapped_lines(note, content_width, theme.feedback.warning));
        }
        details.extend(wrapped_lines(
            &format!("LAN discovery: {}", browsing_state.words()),
            content_width,
            theme.text.subdued,
        ));
        if !known.ways.is_empty() {
            let ways_summary = known
                .ways
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            details.extend(wrapped_lines(
                &format!("Offered ways: {ways_summary}"),
                content_width,
                theme.text.subdued,
            ));
        }
        if !passive.history.is_empty() {
            details.push(Line::styled("Recent history", theme.text.subdued));
            for entry in passive.history.iter().take(4) {
                details.extend(wrapped_lines(
                    &format!("  {}", entry.format_line()),
                    content_width,
                    theme.text.subdued,
                ));
            }
        }
        details.extend(wrapped_lines(
            &format!("Fingerprint: {}", remote.fingerprint),
            content_width,
            theme.text.primary,
        ));
        if let Some(identity) = &remote.identity {
            let shown = shaman_client_model::identity_copy::describe_saved_identity(identity);
            if let Some(failed) = shown.failed_attempt {
                if let Some(saved_label) = failed.saved_pairing_label {
                    details.extend(wrapped_lines(
                        &saved_label,
                        content_width,
                        theme.text.subdued,
                    ));
                }
                details.extend(wrapped_lines(
                    failed.failed_attempt_message,
                    content_width,
                    theme.text.subdued,
                ));
            } else {
                if let Some(alg) = shown.algorithm
                    && !shown.unknown
                {
                    details.extend(wrapped_lines(
                        &format!("Algorithm: {alg}"),
                        content_width,
                        theme.text.subdued,
                    ));
                }
                details.extend(wrapped_lines(
                    shown.storage_claim,
                    content_width,
                    theme.text.subdued,
                ));
            }
        }
        let detail_actions = if state.model.access_reading().is_checking(&remote.name) {
            "Checking connectivity… · y copy fingerprint · h copy redacted history · v hide details"
        } else {
            "c check connectivity · y copy fingerprint · h copy redacted history · v hide details"
        };
        details.extend(wrapped_lines(
            detail_actions,
            content_width,
            theme.text.subdued,
        ));
        details
    } else {
        Vec::new()
    };
    let footer_text = match (
        overlay.removal_armed(),
        selected_row,
        overlay.offer_to_withdraw().is_some(),
    ) {
        (true, Some(PickerRow::Offer(offer)), _) if offer.answer.is_some() => {
            "x end offer and keep original access · any other key cancels"
        }
        (true, Some(PickerRow::Offer(_)), _) => "x confirm declining · any other key cancels",
        (true, Some(PickerRow::Remote(remote)), _)
            if overlay.offers().made_to(&remote.name).is_some() =>
        {
            "x confirm removal, which ends the offer too · any other key cancels"
        }
        (true, _, _) => "x confirm removal · any other key cancels",
        (false, _, true) if overlay.withdrawing == overlay.offer_to_withdraw() => {
            "w confirm withdrawal · any other key cancels"
        }
        (false, Some(PickerRow::Offer(o)), _)
            if shaman_client_model::access::check_pairing(o).is_some() =>
        {
            "c check pairing · x cancel acceptance · Esc close"
        }
        (false, Some(PickerRow::Offer(offer)), _) if offer.is_name_locked() => {
            "↑↓ choose · x cancel acceptance · Esc close"
        }
        (false, Some(PickerRow::Offer(o)), _) if o.answer.is_some() => {
            "↑↓ choose · Enter change name · x cancel acceptance · Esc close"
        }
        (false, Some(PickerRow::Offer(_)), _) => {
            "↑↓ choose · Enter name & accept · x decline · Esc close"
        }
        (false, _, true) => {
            "↑↓ choose · c check · a pair another · w withdraw offer · e edit · x remove · Esc close"
        }
        (false, Some(PickerRow::Remote(_)), false) => {
            "↑↓ choose · c check · v details · a pair another · e edit · x remove · Esc close"
        }
        (false, _, false) => "↑↓ choose · a pair another · e edit · x remove · Esc close",
    };
    let review = if let (true, Some(PickerRow::Offer(o))) = (overlay.removal_armed(), selected_row)
    {
        Some(shaman_client_model::access::ending_offer(
            &pair_back::said_name(&o.peer),
        ))
    } else if let (true, Some(PickerRow::Remote(remote))) = (overlay.removal_armed(), selected_row)
    {
        let target = shaman_client_model::access::RemoteTarget::from(remote);
        let words = target.words();
        Some(state.model.removal_effects(
            &shaman_client_model::access::RemovalTarget::Remote(target),
            THIS_MACHINE,
            &words,
        ))
    } else {
        None
    };
    let mut footer_lines = review.map_or_else(Vec::new, |s| {
        wrapped_lines(&s, content_width, theme.feedback.warning)
    });
    footer_lines.extend(wrapped_lines(
        footer_text,
        area.width.saturating_sub(2),
        theme.text.subdued,
    ));
    let remote_capacity = usize::from(area.height.saturating_sub(2)).saturating_sub(
        1 + footer_lines.len()
            + note_rows
            + step_notice.len()
            + detail.len()
            + through.len()
            + offer_detail.len()
            + remote_identity_detail.len(),
    );
    let current = |origin: &Origin| {
        if state.model.landing_origin() == origin {
            " [current]"
        } else {
            ""
        }
    };
    let mut remote_rows = vec![Line::styled(
        format!(
            "{}{THIS_MACHINE}{}",
            if overlay.selected() == 0 {
                "› "
            } else {
                "  "
            },
            current(&Origin::Local)
        ),
        if overlay.selected() == 0 {
            theme.selection.focused
        } else {
            theme.text.primary
        },
    )];
    remote_rows.extend(overlay.remotes().iter().enumerate().map(|(index, remote)| {
        let row_index = index + 1;
        let prefix = if row_index == overlay.selected() {
            "› "
        } else {
            "  "
        };
        let offered = overlay
            .offers()
            .made_to(&remote.name)
            .map_or("", |_| " · offered to pair back");
        // What it lets this side do there, as it last said.
        let known = state.model.remotes().named(&remote.name);
        let access = RemoteAccess::of(known.unwrap_or(remote))
            .summary()
            .map_or_else(String::new, |summary| format!(" · {summary}"));
        // Whatever is cut where the row runs out of room, that the Landing
        // stands there is not.
        Line::styled(
            format!(
                "{prefix}{}{}  {}{access}{offered}",
                remote.name,
                current(&Origin::Remote(remote.name.clone())),
                overlay.status_label(&remote.name),
            ),
            if row_index == overlay.selected() {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        )
    }));
    if let Some(rows) = overlay.picker_rows() {
        remote_rows.extend(rows.offers().map(|(index, offer)| {
            let selected = index == overlay.selected();
            let answered = offer.answer.as_ref().map_or("", |answer| {
                if answer.redeeming {
                    return " · pairing now";
                }
                if offer.is_paused() {
                    " · paused"
                } else {
                    " · waiting on it"
                }
            });
            Line::styled(
                format!(
                    "{}{}{answered}",
                    if selected { "› " } else { "  " },
                    pair_back::held_row(offer, now),
                ),
                if selected {
                    theme.selection.focused
                } else {
                    theme.text.primary
                },
            )
        }));
    }
    lines.extend(step_notice);
    lines.extend(overlay.remotes_window().show(
        remote_rows,
        remote_capacity,
        Some(overlay.selected()),
    ));
    lines.extend(detail);
    lines.extend(through);
    lines.extend(offer_detail);
    lines.extend(remote_identity_detail);
    lines.extend(note);
    // An armed removal says so where the keys are taught, so the second press
    // is the reader's own and every other key is plainly the way out.
    lines.extend(footer_lines);
    render_overlay_box(
        frame,
        state,
        SelectionSurface::Connect,
        area,
        lines,
        " Connect ",
        theme,
    );
}

/// What Configure Remote's keys say, the option to pair back having them or not.
fn pair_back_keys(
    details: &ConnectDetails<'_>,
    option: &PairBackOption,
    replacing: bool,
    retry: bool,
) -> String {
    if retry {
        return "Enter retry saving · Esc close".into();
    }
    let action = if replacing { "pair again" } else { "pair" };
    if details.prepared.is_none() {
        return "Enter verify again · Esc cancel".into();
    }
    if !details.pair_back_focused {
        return format!("↑↓ move · Shift+↑↓ reorder · Tab field · Enter {action} · Esc cancel");
    }
    let acting = match option {
        PairBackOption::Hidden | PairBackOption::Offerable => String::new(),
        PairBackOption::Withheld { .. } if details.pair_back.chosen() => {
            "Space clear offer · ".to_owned()
        }
        PairBackOption::Withheld { can_add: false, .. } => String::new(),
        PairBackOption::Withheld { fix, .. } => {
            let fix = fix
                .as_ref()
                .map_or(String::new(), |fix| format!("Space {} · ", fix.label()));
            format!("{fix}a add a relay · ")
        }
    };
    format!("{acting}↑↓ move · Tab field · Enter {action} · Esc cancel")
}

/// Configure Remote's option to pair back, off by default, and all it says: why
/// it cannot be offered where it cannot, what the Relay list did for it, and,
/// with its key on it, what that key opens. The key acts only where the frame
/// showed that whole, which the caller judges.
fn pair_back_lines(
    details: &ConnectDetails<'_>,
    option: &PairBackOption,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    if *option == PairBackOption::Hidden {
        return Vec::new();
    }
    let offerable = *option == PairBackOption::Offerable;
    let mark = match (details.pair_back.chosen(), offerable) {
        (true, _) => "[x]",
        (false, true) => "[ ]",
        (false, false) => "[-]",
    };
    let cursor = if details.pair_back_focused {
        "› "
    } else {
        "  "
    };
    let row = format!(
        "{cursor}{mark} Also let {} reach this machine",
        pair_back::said_name(details.name.trim())
    );
    let row = if details.pair_back_focused && offerable {
        format!("{row} · Space toggle")
    } else {
        row
    };
    // Why it cannot be chosen is on the row, so a reader pairing one way is told
    // without coming to it, wrapping if it must unless a refusal needs the room;
    // the rest waits for the keys.
    let row = match option {
        PairBackOption::Withheld { brief, .. }
            if details.error.is_none() || row.width() + brief.width() + 3 <= usize::from(width) =>
        {
            format!("{row} · {brief}")
        }
        _ => row,
    };
    let mut lines = wrapped_lines(
        &row,
        width,
        if details.pair_back_focused {
            theme.selection.focused
        } else {
            theme.text.primary
        },
    );
    if details.pair_back_focused {
        match option {
            PairBackOption::Hidden => {}
            PairBackOption::Offerable => lines.extend(wrapped_lines(
                shaman_client_model::invite::OFFER_TERMS,
                width,
                theme.text.subdued,
            )),
            PairBackOption::Withheld { why, fix, .. } => {
                lines.extend(wrapped_lines(why, width, theme.feedback.warning));
                if let Some(statement) = fix.as_ref().and_then(OfferFix::statement) {
                    lines.extend(wrapped_lines(statement, width, theme.text.subdued));
                }
            }
        }
    }
    for note in details.pair_back.notes() {
        lines.extend(wrapped_lines(
            &note.text,
            width,
            if note.failed {
                theme.feedback.error
            } else {
                theme.text.subdued
            },
        ));
    }
    lines
}

/// `/pair`: the Invite field, and the machines found at the Server's Relays,
/// grouped by Relay. The machines come first once there are any, unless the
/// reader has begun on the Invite, so it stays where they began; with none,
/// pasting an Invite is the first thing shown. Whichever comes first, an Invite
/// pasted or typed lands in the field.
fn invite_entry_lines(
    state: &TuiState,
    invite: &str,
    error: Option<&str>,
    area: Rect,
    on_windows: bool,
    theme: &Theme,
) -> (Vec<Line<'static>>, Option<usize>) {
    let width = area.width.saturating_sub(2);
    let overlay = &state.connect_overlay;
    let machines = &state.model.discovery;
    let on_the_field = machines.selected_fingerprint().is_none();
    let mut field = vec![Line::styled(
        "Paste invite",
        theme.text.primary.add_modifier(Modifier::BOLD),
    )];
    field.push(if invite.is_empty() {
        Line::styled(if on_the_field { "▏" } else { "" }, theme.text.primary)
    } else {
        Line::styled("Invite entered", theme.text.primary)
    });
    if let Some(error) = error {
        field.extend(wrapped_lines(error, width, theme.feedback.error));
    }
    let mut below = Vec::new();
    let mut wsl_row_in_below = None;
    let saved = state.model.machines();
    let manage = machines
        .selected()
        .and_then(|m| m.saved_remote(&saved))
        .is_some();
    if machines.missing().is_some() {
        below.extend(wrapped_lines("No longer listed", width, theme.text.subdued));
    }
    if let Some(machine) = machines.details() {
        for text in machine.details(machines, &saved).lines() {
            below.extend(wrapped_lines(text, width, theme.text.subdued));
        }
    }
    if let Some(status) = machines.status() {
        let text = if !machines.any_relays() && !machines.is_looking() {
            format!("{status} Log in with /relay.")
        } else {
            status.into()
        };
        below.extend(wrapped_lines(&text, width, theme.text.subdued));
    }
    if let Some(note) = machines.note() {
        below.extend(wrapped_lines(note, width, theme.text.primary));
    }
    if on_windows {
        wsl_row_in_below = Some(below.len());
        below.push(Line::styled(
            truncate_to_width(
                &format!(
                    "{}  (Ctrl+W)",
                    shaman_client_model::wsl::PAIR_WSL_SHORTCUT_COPY
                ),
                usize::from(width),
            ),
            theme.accent.primary,
        ));
    }
    let walking = match (on_the_field, machines.any_relays()) {
        (false, _) if machines.missing().is_some() => "Tab invite · ",
        (false, _) if manage => "Enter Manage remote · Ctrl+G Pair again · Tab invite · ",
        (false, _) => "↑↓ choose · Ctrl+G Paste invite · Tab invite · ",
        (true, true) => "↑↓ machines · Enter inspect · ",
        (true, false) => "Enter inspect · ",
    };
    if let Some(machine) = machines.selected() {
        let hint = match state.model.interactive_available() {
            Err(reason) => reason,
            Ok(()) if machines.waiting_relays(&machine.fingerprint).is_empty() => {
                shaman_client_model::interactive::NO_WAITING
            }
            Ok(()) if manage => {
                "Ctrl+Y Pair interactively · Use the same account on a shared relay."
            }
            Ok(()) => "Enter Pair interactively · Use the same account on a shared relay.",
        };
        below.extend(wrapped_lines(hint, width, theme.text.subdued));
    }
    if machines.selected().is_none()
        && let Err(reason) = state.model.interactive_available()
    {
        below.extend(wrapped_lines(reason, width, theme.text.subdued));
    }
    let again = if machines.can_refresh() {
        "Ctrl+R Refresh · "
    } else {
        ""
    };
    below.extend(wrapped_lines(
        &format!("{walking}{again}Esc close"),
        width,
        theme.text.subdued,
    ));

    let room = usize::from(area.height.saturating_sub(2));
    let capacity = room.saturating_sub(field.len() + below.len());
    let found = found_machine_lines(&overlay.machines_window, machines, capacity, width, theme);
    let begun_on_the_invite = on_the_field || !invite.is_empty() || error.is_some();
    let mut lines = Vec::new();
    if machines.any() && !begun_on_the_invite {
        lines.extend(found);
        lines.extend(field);
    } else {
        lines.extend(field);
        lines.extend(found);
    }
    let below_start = lines.len();
    lines.extend(below);
    let wsl_row = wsl_row_in_below.map(|offset| below_start + offset);
    (lines, wsl_row)
}

/// A Relay's address as a group is headed by: without the scheme a bare address
/// is taken to have.
fn relay_heading(address: &str) -> &str {
    address.strip_prefix("https://").unwrap_or(address)
}

/// What the window of `capacity` Rows shows of the machines found, each group
/// headed by its Relay and how it stands.
fn found_machine_lines(
    window: &super::list_window::ListWindow,
    machines: &FoundMachines,
    capacity: usize,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let selected = machines.selected_fingerprint();
    let row_width = usize::from(width);
    let name_width = machines
        .machines()
        .map(|machine| machine.shown_name().width())
        .max()
        .unwrap_or(0)
        .min(row_width / 2);
    let mut entries = Vec::new();
    let mut lines: Vec<Vec<Line<'static>>> = Vec::new();
    let mut focus = None;
    for group in machines.groups() {
        let host = relay_heading(&group.address);
        let heading = wrapped_lines(
            &format!("On {host} · {}", group.status(machines)),
            width,
            theme.text.subdued,
        );
        entries.push(WindowEntry::passive(heading.len()));
        lines.push(heading);
    }
    for waiting in [true, false] {
        let mut rows = machines.section(waiting).peekable();
        if rows.peek().is_none() {
            continue;
        }
        entries.push(WindowEntry::passive(1));
        lines.push(vec![Line::styled(
            format!(
                "{} · Unverified",
                super::found_machines::waiting_label(waiting)
            ),
            theme.text.subdued,
        )]);
        for machine in rows {
            let chosen = selected == Some(machine.fingerprint.as_str());
            if chosen {
                focus = Some(entries.len());
            }
            entries.push(WindowEntry::ROW);
            lines.push(vec![found_machine_row(
                machine,
                machines.stale(machine),
                chosen,
                name_width,
                row_width,
                theme,
            )]);
        }
    }
    window.reveal();
    let shown = window.settle(&entries, capacity, focus);
    lines
        .into_iter()
        .skip(shown.start)
        .take(shown.len())
        .flatten()
        .take(capacity)
        .collect()
}

/// One machine's row: its name, told apart where it must be, how it stands, and
/// any other Relay that lists it.
fn found_machine_row(
    machine: &FoundMachine,
    refreshing: bool,
    chosen: bool,
    name_width: usize,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let marker = if chosen { "› " } else { "  " };
    let name = match &machine.told_apart {
        Some(told_apart) => {
            let told_apart = format!(" ({told_apart})");
            let kept = name_width.saturating_sub(told_apart.width());
            format!("{}{told_apart}", truncate_to_width(&machine.name, kept))
        }
        None => machine.name.clone(),
    };
    let name = truncate_to_width(&name, name_width);
    let padding = " ".repeat(name_width.saturating_sub(name.width()));
    let state = super::found_machines::waiting_label(!machine.waiting_at.is_empty());
    let also = if matches!(machine.state, MachineState::RemoteAlready(_)) {
        " · Possible match · Already a remote"
    } else {
        ""
    };
    let badge = if refreshing { "Refreshing… · " } else { "" };
    Line::styled(
        truncate_to_width(
            &format!("{marker}{name}{padding}  {badge}{state}{also}"),
            width,
        ),
        if chosen {
            theme.selection.focused
        } else if machine.state == MachineState::NotServing {
            theme.text.subdued
        } else {
            theme.text.primary
        },
    )
}

/// The Client's own Server's Relays, the entry a Relay is added from, and the
/// display of a login under way at one.
fn render_relay_overlay(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let overlay = &state.relay_overlay;
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(96),
        main.height.saturating_sub(2).min(18),
    );
    let content_width = area.width.saturating_sub(2);
    if state
        .model
        .identity_step
        .is_open_for(RequestingOverlay::Relay)
        && let Some(step_lines) = state.model.identity_step.render_lines(content_width, theme)
    {
        render_overlay_box(
            frame,
            state,
            SelectionSurface::Relay,
            area,
            step_lines,
            " Relays ",
            theme,
        );
        return;
    }
    let heading =
        |text: String| Line::styled(text, theme.text.primary.add_modifier(Modifier::BOLD));
    let mut lines = Vec::new();
    if state.model.identity_absent() && state.identity_step_notice.is_none() {
        lines.push(Line::styled(
            shaman_client_model::identity_copy::NO_IDENTITY_CREATED_YET,
            theme.text.subdued,
        ));
    }
    if let Some((RequestingOverlay::Relay, text, warning)) = &state.identity_step_notice {
        lines.extend(wrapped_lines(
            text,
            content_width,
            if *warning {
                theme.feedback.warning
            } else {
                theme.feedback.success
            },
        ));
    }
    if let Some(label) = overlay.loading_label() {
        lines.push(Line::styled(label, theme.text.subdued));
    } else if let Some((address, error)) = overlay.address_entry() {
        lines.push(heading("Add a relay".to_owned()));
        lines.push(Line::styled("Relay address", theme.text.subdued));
        lines.extend(wrapped_lines(
            &format!("> {address}▏"),
            content_width,
            theme.selection.focused,
        ));
        if let Some(error) = error {
            lines.extend(
                TextLayout::new(error, content_width)
                    .rows()
                    .map(|row| Line::styled(row.text.to_owned(), theme.feedback.error)),
            );
        }
        lines.extend(wrapped_lines(
            if overlay.asked_by().is_none() {
                "Enter add · Ctrl+Enter add and log in · Esc back"
            } else {
                "Enter add · Esc back"
            },
            content_width,
            theme.text.subdued,
        ));
    } else if let Some((address, login)) = overlay.login_display() {
        lines.extend(relay_login_lines(
            state
                .model
                .access_reading()
                .entries
                .browser_failed(login.attempt),
            address,
            login,
            overlay
                .held(address)
                .map(|r| {
                    shaman_client_model::relays::login_warning(
                        r,
                        state.model.settings().serving.enabled,
                    )
                })
                .as_deref(),
            content_width,
            theme,
        ));
    } else {
        lines.push(heading("Relays".to_owned()));
        let relays = overlay.relays();
        // A listing that failed is said above whatever the list holds — a
        // Relay added since, say — until a listing lands.
        if let Some(error) = overlay.listing_error() {
            lines.extend(
                TextLayout::new(error, content_width)
                    .rows()
                    .map(|row| Line::styled(row.text.to_owned(), theme.feedback.error)),
            );
        }
        // The note is laid out first, so the list is given only the Rows its
        // wrapped note and the keys beneath leave it.
        let note = overlay.note().map_or_else(Vec::new, |(note, failed)| {
            let style = if failed {
                theme.feedback.error
            } else {
                theme.text.subdued
            };
            TextLayout::new(note, content_width)
                .rows()
                .map(|row| Line::styled(row.text.to_owned(), style))
                .collect::<Vec<_>>()
        });
        // The keys are taught for the Relay the reader is on: a login is
        // offered for renewal, never just because the relay is unreachable.
        // An armed removal says so where the keys are taught, so the second
        // press is the reader's own and every other key is plainly the way
        // out. They wrap rather than run off a narrow box, and are laid out
        // before the list, which is given only the Rows they leave it.
        let keys = if let Some(review) = &state.model.access_reading().entries.serving_review {
            let warning =
                shaman_client_model::relays::serving_confirmation(&review.address, review.on);
            format!("{warning}\ns confirm · any other key cancels")
        } else if let Some((address, review)) = &state.model.access_reading().entries.review
            && let Some(entry) = relays.iter().find(|r| r.address == *address)
        {
            let warning = shaman_client_model::relays::confirmation(entry, review);
            format!("{warning}\nx confirm removal · any other key cancels")
        } else if relays.is_empty() {
            "a add · Esc close".to_owned()
        } else {
            let offer = overlay
                .selected_offer()
                .map(|offer| format!("{offer} · "))
                .unwrap_or_default();
            let serve = match overlay.selected_serve_through() {
                Some(true) => "s stop serving through · ",
                Some(false) => "s serve through · ",
                None => "",
            };
            // A Relay a Config Document pins is not its reader's to remove
            // here, which `x` says, naming the document, if they press it.
            let remove = if overlay.selected_pinned() {
                ""
            } else {
                "x remove · "
            };
            format!("↑↓ choose · a add · {offer}{serve}{remove}Esc close")
        };
        let keys = TextLayout::new(&keys, content_width)
            .rows()
            .map(|row| Line::styled(row.text.to_owned(), theme.text.subdued))
            .collect::<Vec<_>>();
        if relays.is_empty() {
            if overlay.listing_error().is_none() {
                lines.push(Line::styled("No relays added", theme.text.subdued));
            }
        } else {
            let capacity = usize::from(area.height.saturating_sub(2))
                .saturating_sub(lines.len() + note.len() + keys.len());
            let groups = relays
                .iter()
                .enumerate()
                .map(|(index, relay)| {
                    let status = overlay.status(relay);
                    let status = if let Some(document) = &relay.pinned_in {
                        format!("{status} · pinned in {document}")
                    } else {
                        status
                    };
                    let status = if let Some(account) = &relay.account
                        && relay.state != crate::protocol::RelayState::LoggedIn
                    {
                        format!(
                            "{status} · Account {} ({})",
                            account.username, account.provider
                        )
                    } else {
                        status
                    };
                    let serving = state.settings().serving.enabled;
                    let availability = shaman_client_model::relays::availability(relay, serving);
                    let mut status = format!("{status} · Serve through · {availability}");
                    if let Some(warning) =
                        shaman_client_model::relays::resume_warning(relay, serving)
                    {
                        status.push(' ');
                        status.push_str(warning);
                    }
                    let status = if relay.pinned_in.is_none() {
                        format!("{status} · Added locally")
                    } else {
                        status
                    };
                    relay_entry_lines(
                        relay,
                        &status,
                        index == overlay.selected(),
                        content_width,
                        theme,
                    )
                })
                .collect::<Vec<_>>();
            // How a Relay stands wraps beneath its address across as many
            // Rows as the box is narrow, so each Relay is one entry however
            // many Rows it takes.
            let entries = groups
                .iter()
                .map(|group| WindowEntry::focusable(group.len()))
                .collect::<Vec<_>>();
            let shown = overlay
                .window()
                .settle(&entries, capacity, Some(overlay.selected()));
            let windowed = shown.len() < groups.len();
            let listed = lines.len();
            lines.extend(
                groups
                    .into_iter()
                    .skip(shown.start)
                    .take(shown.len())
                    .flatten()
                    .take(capacity),
            );
            // A list too long for the box keeps the note and the keys on its
            // last Rows, whatever Rows its Relays leave over.
            if windowed {
                lines.resize(listed + capacity, Line::default());
            }
        }
        lines.extend(note);
        lines.extend(keys);
    }
    render_overlay_box(
        frame,
        state,
        SelectionSurface::Relay,
        area,
        lines,
        // What a surface asked for stands where the reader is, in that surface.
        match overlay.asked_by() {
            Some(RelaySurface::Serve) => " Serve ",
            Some(RelaySurface::Connect) => " Connect ",
            None => " Relay ",
        },
        theme,
    );
}

/// Where its reader goes to finish `login` at the Relay at `address`, and
/// the code they enter there, each copyable, beneath what the login is for
/// where `context` says.
fn relay_login_lines(
    browser_failed: bool,
    address: &str,
    login: &crate::protocol::RelayLogin,
    context: Option<&str>,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let heading = theme.text.primary.add_modifier(Modifier::BOLD);
    let mut lines = wrapped_lines(&format!("Log in at {address}"), width, heading);
    let Some(login) = &login.instructions else {
        lines.extend(wrapped_lines(
            "Waiting for the login started in another client…",
            width,
            theme.text.subdued,
        ));
        return lines;
    };
    if let Some(context) = context {
        lines.extend(wrapped_lines(context, width, theme.text.subdued));
    }
    lines.push(Line::styled(
        "Visit this address on any device",
        theme.text.subdued,
    ));
    lines.extend(wrapped_lines(
        &login.verification_uri,
        width,
        theme.text.primary,
    ));
    lines.push(Line::styled("and enter this code", theme.text.subdued));
    lines.push(Line::styled(login.user_code.clone(), heading));
    if browser_failed {
        lines.extend(wrapped_lines(
            shaman_client_model::relays::BROWSER_FAILED,
            width,
            theme.feedback.error,
        ));
    }
    lines.push(Line::styled("Waiting for the login…", theme.text.subdued));
    lines.extend(wrapped_lines(
        "o open browser · a copy address · c copy code · Esc back",
        width,
        theme.text.subdued,
    ));
    lines
}

/// A way, after `prefix`, wrapped whole beneath it however narrow `width`
/// — a way is never shortened, for what it names is where the Server will
/// connect — and saying `standing` of it beside it where that fits, and on
/// a Row of its own beneath where it does not.
fn way_lines(
    prefix: &str,
    way: &str,
    standing: Option<&str>,
    width: u16,
    style: Style,
) -> Vec<Line<'static>> {
    if let Some(standing) = standing {
        let beside = format!("{prefix}{way} · {standing}");
        if beside.width() <= usize::from(width) {
            return vec![Line::styled(beside, style)];
        }
    }
    let indent = " ".repeat(prefix.width());
    let room = width.saturating_sub(u16::try_from(prefix.width()).unwrap_or(u16::MAX));
    let mut lines = TextLayout::new(way, room)
        .rows()
        .enumerate()
        .map(|(row, laid)| {
            let lead = if row == 0 { prefix } else { indent.as_str() };
            Line::styled(format!("{lead}{}", laid.text), style)
        })
        .collect::<Vec<_>>();
    if let Some(standing) = standing {
        lines.push(Line::styled(format!("{indent}  {standing}"), style));
    }
    lines
}

/// `keys` said one after another, each kept whole on a line where it fits on one.
pub(super) fn key_lines(keys: &[&str], width: u16, style: Style) -> Vec<Line<'static>> {
    const BETWEEN: &str = " · ";
    let mut lines = Vec::<String>::new();
    for key in keys {
        match lines.last_mut() {
            Some(line)
                if UnicodeWidthStr::width(format!("{line}{BETWEEN}{key}").as_str())
                    <= usize::from(width) =>
            {
                line.push_str(BETWEEN);
                line.push_str(key);
            }
            _ => lines.push((*key).to_owned()),
        }
    }
    lines
        .iter()
        .flat_map(|line| wrapped_lines(line, width, style))
        .collect()
}

/// `text` wrapped to `width`, each Row of it in `style`.
pub(super) fn wrapped_lines(text: &str, width: u16, style: Style) -> Vec<Line<'static>> {
    TextLayout::new(text, width)
        .rows()
        .map(|row| Line::styled(row.text.to_owned(), style))
        .collect()
}

/// A Relay's entry: its address, whole, then how it stands beneath, each
/// wrapped across as many Rows as it takes.
fn relay_entry_lines(
    relay: &crate::protocol::Relay,
    status: &str,
    selected: bool,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let (prefix, address_style, status_style) = if selected {
        ("› ", theme.selection.focused, theme.selection.focused)
    } else {
        ("  ", theme.text.primary, theme.text.subdued)
    };
    way_lines(prefix, &relay.address, None, width, address_style)
        .into_iter()
        .chain(
            TextLayout::new(status, width.saturating_sub(4))
                .rows()
                .map(|row| Line::styled(format!("    {}", row.text), status_style)),
        )
        .collect()
}

/// The Context Breakdown of the open Session: each source's tokens and share
/// of the window, its largest items beneath it, then what is held back and
/// what is free. A breakdown taller than the box scrolls within it.
fn render_context_overlay(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let overlay = &state.context_overlay;
    let lines = match overlay.view() {
        ContextOverlayView::Reading => vec![Line::styled(
            super::context_overlay::READING_TEXT,
            theme.text.subdued,
        )],
        ContextOverlayView::Failed(message) => {
            vec![Line::styled(message.to_owned(), theme.feedback.error)]
        }
        ContextOverlayView::Unsupported { provider, fill } => fill
            .map(|fill| Line::styled(fill, theme.text.primary.add_modifier(Modifier::BOLD)))
            .into_iter()
            .chain([Line::styled(
                super::context_overlay::unsupported_sentence(provider),
                theme.text.subdued,
            )])
            .collect(),
        ContextOverlayView::Unavailable { reason, fill } => {
            let width = usize::from(main.width.saturating_sub(4).min(72).saturating_sub(2));
            fill.map(|fill| Line::styled(fill, theme.text.primary.add_modifier(Modifier::BOLD)))
                .into_iter()
                .chain(wrapped_lines(
                    reason,
                    u16::try_from(width).unwrap_or(u16::MAX),
                    theme.text.subdued,
                ))
                .collect()
        }
        ContextOverlayView::Rows(rows) => {
            let width = usize::from(main.width.saturating_sub(4).min(72).saturating_sub(2));
            rows.iter()
                .map(|row| context_row_line(row, width, theme))
                .collect()
        }
    };
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(main.height.saturating_sub(2));
    let area = centered_rect(main, main.width.saturating_sub(4).min(72), height);
    let viewport = usize::from(area.height.saturating_sub(2));
    let first = overlay.first_row(lines.len(), viewport);
    let lines = lines.into_iter().skip(first).take(viewport).collect();
    render_overlay_box(
        frame,
        state,
        SelectionSurface::Context,
        area,
        lines,
        " Context ",
        theme,
    );
}

/// One row of a Context Breakdown, its label left and its figures in right-
/// aligned columns: tokens, then the share of the window where there is one.
fn context_row_line(row: &ContextRow, width: usize, theme: &Theme) -> Line<'static> {
    const TOKENS: usize = 8;
    const SHARE: usize = 6;
    let label_width = width.saturating_sub(TOKENS + SHARE);
    let columns = |label: String, tokens: &str, share: &str| {
        let padding = label_width.saturating_sub(UnicodeWidthStr::width(label.as_str()));
        format!(
            "{label}{}{tokens:>TOKENS$}{share:>SHARE$}",
            " ".repeat(padding)
        )
    };
    match row {
        ContextRow::Fill(text) => Line::styled(
            truncate_to_width(text, width),
            theme.text.primary.add_modifier(Modifier::BOLD),
        ),
        ContextRow::Note(text) => Line::styled(truncate_to_width(text, width), theme.text.subdued),
        ContextRow::Blank => Line::default(),
        ContextRow::Part {
            label,
            tokens,
            share,
        } => Line::styled(
            columns(
                truncate_to_width(label, label_width.saturating_sub(1)),
                tokens,
                share.as_deref().unwrap_or(""),
            ),
            theme.text.primary,
        ),
        // An item is often a path, whose end says more than its start.
        ContextRow::Item { label, tokens } => {
            let room = label_width.saturating_sub(3);
            let label = if UnicodeWidthStr::width(label.as_str()) > room {
                format!("…{}", tail_to_width(label, room.saturating_sub(1)))
            } else {
                label.clone()
            };
            Line::styled(
                columns(format!("  {label}"), tokens, ""),
                theme.text.subdued,
            )
        }
        ContextRow::Capacity {
            label,
            tokens,
            share,
        } => Line::styled(
            columns((*label).to_owned(), tokens, share),
            theme.text.subdued,
        ),
    }
}

fn render_serve_overlay(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let overlay = &state.serve_overlay;
    if let Some(view) = overlay.qr_code(state.invite_now()) {
        render_invite_qr_code(frame, state, view, theme);
        return;
    }
    let area = |height: u16| {
        centered_rect(
            main,
            main.width.saturating_sub(4).min(112),
            main.height.saturating_sub(2).min(height),
        )
    };
    let mut draw = |area: Rect, title: &str, lines: Vec<Line<'static>>| {
        let surface = SelectionSurface::Serve;
        render_overlay_box(frame, state, surface, area, lines, title, theme);
    };
    const VIEW: &str = " Serving and peers ";
    const INVITE: &str = " Serve ";
    if state
        .model
        .identity_step
        .is_open_for(RequestingOverlay::Serve)
    {
        let step_area = area(20);
        if let Some(lines) = state
            .model
            .identity_step
            .render_lines(step_area.width.saturating_sub(2), theme)
        {
            return draw(step_area, INVITE, lines);
        }
    }
    if overlay.is_preparing() {
        let lines = vec![Line::styled("Preparing serving…", theme.text.subdued)];
        return draw(area(18), INVITE, lines);
    }
    if let Some(editor) = overlay.grant_editor() {
        let area = area(if editor.peer_id.is_some() { 19 } else { 27 });
        let title = if editor.peer_id.is_some() {
            VIEW
        } else {
            INVITE
        };
        let lines = serve::grant_editor_lines(state, editor, area, theme);
        return draw(area, title, lines);
    }
    let Some(grant) = overlay.invite_grant() else {
        let area = area(26);
        return draw(area, VIEW, serve::peers_lines(state, area, theme));
    };
    // Use the outer margins for the mandatory review when space is tight.
    let area = centered_rect(main, area(38).width, main.height.min(38));

    // A software-backed identity key is said first, whatever else `/serve`
    // shows, and quiet where the key is hardware-backed.
    let identity = serve_identity_lines(state, area.width.saturating_sub(2), theme);
    // The picker shares out what Rows the identity line leaves it.
    let rows = u16::try_from(identity.len()).unwrap_or(u16::MAX);
    let picker_area = Rect {
        height: area.height.saturating_sub(rows),
        ..area
    };
    let mut lines = identity;
    lines.extend(serve_picker_lines(state, &grant, picker_area, theme));
    draw(area, INVITE, lines);
}

/// What `/serve`'s key moving a software-backed identity key to hardware
/// says, where it is offered.
const MOVE_TO_HARDWARE_KEY: &str = "h move to hardware";

/// What `/serve`'s key keeping the Notice that hardware could keep the key
/// dismissed for good says, where that Notice stands.
const DISMISS_IDENTITY_NOTICE_KEY: &str = "d don't remind me again";

/// The Rows `/serve` shows for this machine's local identity: quiet persistent
/// actual storage + algorithm (absent / present / unreadable / unusable /
/// unsupported), persistent protection warning ONLY for software alone, easy
/// full 64-hex fingerprint reveal (`f`) and copy (`y`), and voluntary strongest
/// upgrade offer (`h` / `d`).
fn serve_identity_lines(state: &TuiState, width: u16, theme: &Theme) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some((RequestingOverlay::Serve, text, warning)) = &state.identity_step_notice {
        lines.extend(wrapped_lines(
            text,
            width,
            if *warning {
                theme.feedback.warning
            } else {
                theme.feedback.success
            },
        ));
    }
    let Some(standing) = state.model.identity_standing() else {
        return lines;
    };
    let keys = state.serve_identity_keys();
    if let Some(record) = &standing.record {
        let shown = shaman_client_model::identity_copy::describe_local_record(record);
        let is_legacy_p256 = matches!(
            record,
            crate::protocol::LocalIdentityRecordState::Present { algorithm, .. }
                if algorithm == "P-256"
        );
        if !is_legacy_p256 {
            let (prefix, style) = match shown.state {
                shaman_client_model::identity_copy::LocalIdentityDisplayState::Present
                    if shown.software_warning.is_some() =>
                {
                    ("! Identity: ", theme.feedback.warning)
                }
                shaman_client_model::identity_copy::LocalIdentityDisplayState::Unreadable
                | shaman_client_model::identity_copy::LocalIdentityDisplayState::Unusable => {
                    ("! Identity: ", theme.feedback.error)
                }
                shaman_client_model::identity_copy::LocalIdentityDisplayState::Unsupported => {
                    ("! Identity: ", theme.feedback.warning)
                }
                shaman_client_model::identity_copy::LocalIdentityDisplayState::Absent
                | shaman_client_model::identity_copy::LocalIdentityDisplayState::Present => {
                    ("Identity: ", theme.text.subdued)
                }
            };
            let mut summary_line = format!("{prefix}{}", shown.summary);
            if matches!(record, crate::protocol::LocalIdentityRecordState::Absent)
                && standing.blast_radius == Default::default()
                && matches!(
                    state.serve_overlay.input_mode(state.serve_ways()),
                    super::serve_overlay::ServeInputMode::Peers
                )
            {
                summary_line.push_str(" · n create identity");
            }
            if matches!(
                record,
                crate::protocol::LocalIdentityRecordState::Unusable { .. }
            ) && keys.move_to_hardware
            {
                summary_line.push_str(" · h replace identity");
            }
            if let Some(detail) = &shown.detail {
                summary_line.push_str(&format!(" ({detail})"));
            }
            lines.extend(wrapped_lines(&summary_line, width, style));
            if let Some(warning) = &shown.software_warning {
                lines.extend(wrapped_lines(warning, width, theme.feedback.warning));
            }
            if let Some(offer) = &standing.upgrade_offer
                && standing.release_build
            {
                let mut offer_line =
                    shaman_client_model::identity_copy::upgrade_offer_summary(offer);
                if keys.move_to_hardware {
                    offer_line.push_str(" · h upgrade identity");
                }
                if keys.dismiss_notice {
                    offer_line.push_str(&format!(" · {DISMISS_IDENTITY_NOTICE_KEY}"));
                }
                lines.extend(wrapped_lines(&offer_line, width, theme.text.primary));
            }
            if state.serve_fingerprint_revealed
                && let Some(fp) = shown.fingerprint.as_deref()
            {
                lines.extend(wrapped_lines(
                    &format!("Fingerprint: {fp}"),
                    width,
                    theme.text.primary,
                ));
                lines.extend(wrapped_lines(
                    "y copy fingerprint · f hide fingerprint",
                    width,
                    theme.text.subdued,
                ));
            }
            return lines;
        }
    }

    // Legacy pre-cutover fallback when `standing.record` is absent or legacy P-256.
    if let Some((tier, _)) = state.software_identity() {
        let kept_in = match tier {
            crate::protocol::SoftwareFallbackTier::System => "platform credential store",
            crate::protocol::SoftwareFallbackTier::File
            | crate::protocol::SoftwareFallbackTier::Unknown => "owner-only file",
        };
        let mut said = format!("! Identity key is software-backed ({kept_in})");
        if keys.move_to_hardware {
            said.push_str(&format!(" · {MOVE_TO_HARDWARE_KEY}"));
        }
        if keys.dismiss_notice {
            said.push_str(&format!(" · {DISMISS_IDENTITY_NOTICE_KEY}"));
        }
        lines.extend(wrapped_lines(&said, width, theme.feedback.warning));
    }
    if state.serve_fingerprint_revealed
        && let Some(fp) = state.local_identity_fingerprint()
    {
        lines.extend(wrapped_lines(
            &format!("Fingerprint: {fp}"),
            width,
            theme.text.primary,
        ));
        lines.extend(wrapped_lines(
            "y copy fingerprint · f hide fingerprint",
            width,
            theme.text.subdued,
        ));
    }
    lines
}

/// The identity modal, centred over the main view and over every overlay:
/// what failed and what can be done about it, or what moving to hardware
/// ends, then its act and `Cancel`, the one the keys are on marked.
fn render_identity_modal(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let Some(view) = state.identity_modal.view() else {
        return;
    };
    let width = main.width.saturating_sub(4).min(88);
    let content_width = width.saturating_sub(2);
    let mut lines = vec![Line::styled(
        view.heading,
        theme.text.primary.add_modifier(Modifier::BOLD),
    )];
    for (said, warning) in &view.said {
        let style = if *warning {
            theme.feedback.warning
        } else {
            theme.text.primary
        };
        lines.extend(wrapped_lines(said, content_width, style));
    }
    if let Some(error) = view.error {
        lines.extend(wrapped_lines(error, content_width, theme.feedback.error));
    }
    let act = if view.acting {
        format!("{}…", view.act)
    } else {
        view.act.to_owned()
    };
    let button = |label: String, focused: bool| {
        if focused {
            Span::styled(format!("[ {label} ]"), theme.selection.focused)
        } else {
            Span::styled(format!("  {label}  "), theme.text.primary)
        }
    };
    let act = button(act, view.on_act);
    let cancel = button(CANCEL.to_owned(), !view.on_act);
    let buttons_row = lines.len();
    let (act_width, cancel_width) = (act.width(), cancel.width());
    lines.push(Line::from(vec![act, Span::raw("  "), cancel]));
    lines.extend(key_lines(
        &["←→ choose", "Enter confirm", "Esc cancel"],
        content_width,
        theme.text.subdued,
    ));
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let area = centered_rect(main, width, height);
    // Where the buttons were drawn, for a press on one to take it as its key
    // would; one the box had no Row for is not drawn, and takes nothing.
    let row = u16::try_from(buttons_row + 1).unwrap_or(u16::MAX);
    if row < area.height.saturating_sub(1) {
        let y = area.y + row;
        let wide = |columns: usize| u16::try_from(columns).unwrap_or(u16::MAX);
        let act = Rect::new(area.x + 1, y, wide(act_width), 1).intersection(area);
        let cancel = Rect::new(act.right() + 2, y, wide(cancel_width), 1).intersection(area);
        state
            .identity_modal
            .drew_buttons(IdentityButtons { act, cancel });
    }
    render_overlay_box(
        frame,
        state,
        SelectionSurface::IdentityModal,
        area,
        lines,
        " Server identity ",
        theme,
    );
}

/// The Invite shown as a QR code, in place of `/serve`'s overlay and over the
/// whole frame so it fits as many terminals as it can. Compact rendering paints
/// the upper module as the cell background and draws `▄` in the lower module's
/// colour only where the two halves differ, in fixed black and white no theme
/// moves; where the frame cannot hold it, or the Invite exceeds QR capacity,
/// copy stays available; where the Invite has ended, it is taken down.
fn render_invite_qr_code(
    frame: &mut Frame<'_>,
    state: &TuiState,
    view: QrCodeView<'_>,
    theme: &Theme,
) {
    let area = frame.area();
    clear_over(frame, state, area);
    frame.render_widget(
        Block::default().style(theme.surface.base.patch(theme.text.primary)),
        area,
    );
    const BACK: &str = "q or Esc back";
    const COPY_AND_BACK: &str = "c copy invite · q or Esc back";
    let copy_status = state.model.issuance().message.as_deref();
    let said = |frame: &mut Frame<'_>, heading: Option<&str>, text: &str, keys: &str| {
        let width = area.width.saturating_sub(4).min(72);
        let mut lines = heading
            .map(|heading| {
                Line::styled(
                    heading.to_owned(),
                    theme.feedback.error.add_modifier(Modifier::BOLD),
                )
            })
            .into_iter()
            .collect::<Vec<_>>();
        lines.extend(wrapped_lines(text, width, theme.text.primary));
        if keys == COPY_AND_BACK
            && let Some(status) = copy_status
        {
            lines.extend(wrapped_lines(status, width, theme.text.primary));
        }
        lines.extend(wrapped_lines(keys, width, theme.text.subdued));
        let height = u16::try_from(lines.len()).unwrap_or(u16::MAX);
        frame.render_widget(Paragraph::new(lines), centered_rect(area, width, height));
    };
    let code = match view {
        QrCodeView::Code(code) => code,
        QrCodeView::Undrawable(why) => {
            return said(
                frame,
                None,
                &format!(
                    "No QR code is drawn, as {why}. Copy the invite instead or press Esc then m to review fewer ways for a replacement"
                ),
                COPY_AND_BACK,
            );
        }
        QrCodeView::Ended(ended) => {
            return said(
                frame,
                Some("This invite no longer works"),
                &format!("{}. The QR code is taken down", ended.why()),
                BACK,
            );
        }
    };
    // The caption takes a row beneath the code.
    let (columns, rows) = (code.columns(), code.rows() + 1);
    let Some((width, height)) = u16::try_from(columns)
        .ok()
        .zip(u16::try_from(rows).ok())
        .filter(|(width, height)| *width <= area.width && *height <= area.height)
    else {
        return said(
            frame,
            None,
            &format!(
                "This terminal is too small for the invite's QR code, which needs {columns} \
                 columns by {rows} rows; it is {} by {}. Enlarge it to scan the code, or copy \
                 the invite instead",
                area.width, area.height
            ),
            COPY_AND_BACK,
        );
    };
    let drawn = centered_rect(area, width, height);
    let code_lines = code
        .compact_rows()
        .into_iter()
        .map(|row| {
            let mut spans = Vec::new();
            let mut current_colors: Option<(u8, u8)> = None;
            let mut run = String::new();
            for cell in row {
                let colors = (cell.fg, cell.bg);
                if current_colors != Some(colors) {
                    if let Some((fg, bg)) = current_colors.take() {
                        spans.push(Span::styled(
                            std::mem::take(&mut run),
                            Style::new().fg(Color::Indexed(fg)).bg(Color::Indexed(bg)),
                        ));
                    }
                    current_colors = Some(colors);
                }
                run.push(cell.glyph);
            }
            if let Some((fg, bg)) = current_colors {
                spans.push(Span::styled(
                    run,
                    Style::new().fg(Color::Indexed(fg)).bg(Color::Indexed(bg)),
                ));
            }
            Line::from(spans)
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(code_lines),
        Rect {
            height: height - 1,
            ..drawn
        },
    );
    let caption = format!(
        "{} · {COPY_AND_BACK}",
        copy_status.unwrap_or("Scan it with Shaman. Confirm on your phone")
    );
    frame.render_widget(
        Paragraph::new(
            Line::styled(
                truncate_to_width(&caption, usize::from(area.width)),
                theme.text.subdued,
            )
            .centered(),
        ),
        Rect::new(area.x, drawn.bottom() - 1, area.width, 1),
    );
}

/// The picker of the ways an Invite may offer, as [`ServePickerLayout`] shares out
/// the box at `area`. Each way is wrapped whole and is one entry however many
/// Rows it takes.
fn serve_picker_lines(
    state: &TuiState,
    grant: &PeerGrant,
    area: Rect,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let overlay = &state.serve_overlay;
    overlay.forget_disclosure_frame();
    let content_width = area.width.saturating_sub(2);
    let height = usize::from(area.height.saturating_sub(2));
    // The listener and the Relays as the Server last pictured them, so the
    // ways follow both while the reader chooses.
    let ways = state.serve_ways();
    let candidates = overlay.candidates(ways);
    let selected = overlay.focused(&candidates);
    let mut rows = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            serve_candidate_lines(candidate, index == selected, content_width, theme)
        })
        .collect::<Vec<_>>();
    let (focused_way, statement, focused_notes) = rows.get(selected).map_or((0, 0, 0), |row| {
        (row.way.len(), row.statement.len(), row.notes.len())
    });
    let statement_fits = ServePickerLayout::statement_fits(focused_way, statement, height);

    let listener = match ways.listener {
        ListenerState::Open { .. } if ways.listener.reachable_by_others() => overlay
            .disclosure_notice(ways)
            .map_or_else(Vec::new, |notice| {
                wrapped_lines(notice, content_width, theme.feedback.warning)
            }),
        ListenerState::Open { .. } => {
            wrapped_lines(LISTENER_LOOPBACK, content_width, theme.text.subdued)
        }
        ListenerState::Off => wrapped_lines(LISTENER_OFF, content_width, theme.text.subdued),
        ListenerState::Failed { reason } => wrapped_lines(
            &format!("{LISTENER_FAILED}{reason}"),
            content_width,
            theme.feedback.error,
        ),
    };
    let no_way = overlay
        .nothing_to_offer(ways)
        .map_or_else(Vec::new, |no_way| {
            wrapped_lines(no_way, content_width, theme.feedback.error)
        });
    let turned_on = serve::turned_on_lines(state, content_width, theme);
    let sharing_review = shaman_client_model::paired_peers::InviteCreationSharingReview::of(
        grant.reads_network(),
        state.model.peers(),
        state.connect_overlay.remotes(),
    );
    let share_mark = if overlay.network_sharing().unwrap_or(false) {
        "x"
    } else {
        " "
    };
    let access_text = if overlay.error().is_some() && content_width < 70 {
        format!("Whoever redeems it gets: {}", grant.summary())
    } else if content_width >= 88 {
        format!(
            "Whoever redeems it gets: {} · [{share_mark}] {} (s to toggle)",
            grant.summary(),
            sharing_review.share_toggle_label
        )
    } else {
        format!(
            "Whoever redeems it gets: {} · [{share_mark}] Share details (s)",
            grant.summary()
        )
    };
    let mut access = wrapped_lines(&access_text, content_width, theme.text.primary);
    use shaman_client_model::invite_ways::{PRESETS, TERMS, permissions};
    // Reserve the terms with the grant before measuring the ways. The grant
    // editor carries the same detail when the picker has only a few rows.
    access.extend(wrapped_lines(TERMS, content_width, theme.text.subdued));
    if area.height >= 32 {
        access.extend(wrapped_lines(
            &permissions(grant),
            content_width,
            theme.text.primary,
        ));
        access.extend(wrapped_lines(PRESETS, content_width, theme.text.subdued));
    }
    let disclosure_text = match &sharing_review.eligible_relationships_summary {
        Some(eligible) => format!("{eligible} {}", sharing_review.disclosure),
        None => sharing_review.disclosure.to_owned(),
    };
    let sharing_disclosure = wrapped_lines(&disclosure_text, content_width, theme.text.subdued);
    let no_relay = overlay.no_relay(ways).map_or_else(Vec::new, |no_relay| {
        wrapped_lines(no_relay, content_width, theme.text.subdued)
    });
    // What has no row to be said on, and what went wrong.
    let mut said = overlay
        .notes_with_no_row(ways)
        .iter()
        .flat_map(|note| wrapped_lines(&note.text, content_width, note_style(note, theme)))
        .collect::<Vec<_>>();
    if let Some(reason) = state.model.invite_udp_failure() {
        said.extend(wrapped_lines(&reason, content_width, theme.feedback.error));
    }
    if ways.selected.mapping_changed && ways.selected.includes_direct() {
        said.extend(wrapped_lines(
            shaman_client_model::invite_ways::MAPPING_CHANGED,
            content_width,
            theme.feedback.error,
        ));
    }
    if let Some(prompt) = overlay.direct_extra_prompt() {
        said.extend(wrapped_lines(
            shaman_client_model::invite_ways::FORWARDING,
            content_width,
            theme.text.primary,
        ));
        let heading = match prompt.kind {
            _ if prompt.sharing => {
                "Share with all paired devices? Enter saves this hostname in settings for existing and future devices, including paused devices. Esc cancels."
            }
            super::serve_overlay::DirectExtraKind::Hostname if prompt.original.is_some() => {
                "Edit invite-only hostname · HOST or HOST:PORT (udp PORT)"
            }
            super::serve_overlay::DirectExtraKind::ManualIp if prompt.original.is_some() => {
                "Edit manual IP · IP:PORT or [IPv6]:PORT (udp PORT)"
            }
            super::serve_overlay::DirectExtraKind::Hostname => {
                "Add invite-only hostname (HOST or HOST:PORT):"
            }
            super::serve_overlay::DirectExtraKind::ManualIp => {
                "Add manual IP endpoint (IP:PORT or [IPv6]:PORT):"
            }
        };
        said.extend(wrapped_lines(
            heading,
            content_width,
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
        said.extend(wrapped_lines(
            &format!("> {}_", prompt.buffer),
            content_width,
            theme.selection.focused,
        ));
    }
    if let Some(error) = overlay.error().or(ways.sources.scan_error.as_deref()) {
        said.extend(wrapped_lines(error, content_width, theme.feedback.error));
    }
    if let Some(last_invite) = overlay.last_invite_said(state.model.live_serial(state.invite_now()))
    {
        said.extend(wrapped_lines(
            &last_invite,
            content_width,
            theme.text.subdued,
        ));
    }
    let too_small = if statement_fits {
        Vec::new()
    } else {
        wrapped_lines(TOO_SMALL, content_width, theme.feedback.error)
    };
    // The keys are taught for the way the reader is on, and not offered where
    // what would make them safe to press cannot be shown.
    let direct_extras_keys = match (
        ways.listener.reachable_by_others(),
        ways.selected.extras.is_empty(),
    ) {
        (true, true) => " · n hostname · m manual IP",
        (true, false) => " · n hostname · m manual IP · e edit · x remove · p share hostname",
        (false, false) => " · e edit · x remove · p share hostname",
        (false, true) => "",
    };
    let build_keys = |extras: &str| {
        if let Some(prompt) = overlay.direct_extra_prompt() {
            if prompt.sharing {
                "Enter share · Esc cancel"
            } else if prompt.original.is_some() {
                "Enter save · Esc cancel"
            } else {
                "Enter add · Esc cancel"
            }
            .to_owned()
        } else {
            match candidates.get(selected) {
                None => format!("a add relay{extras} · g change access · Esc back"),
                Some(_) if !statement_fits => "↑↓ move · a add relay · Esc back".to_owned(),
                Some(candidate) => {
                    let action = candidate
                        .action
                        .map_or_else(String::new, |action| format!("Space {} · ", action.label()));
                    format!(
                        "↑↓ move · {action}a add relay{extras} · g change access · Enter issue invite · Esc back"
                    )
                }
            }
        }
    };
    let mut keys = wrapped_lines(
        &build_keys(direct_extras_keys),
        content_width,
        theme.text.subdued,
    );
    let no_address = candidates.is_empty() && matches!(ways.listener, ListenerState::Open { .. });
    let needs_with_keys = |key_lines: usize| ServePickerNeeds {
        height,
        listener: listener.len(),
        focused_way,
        statement,
        focused_notes,
        too_small: too_small.len(),
        turned_on: turned_on.len(),
        grant: access.len(),
        sharing_disclosure: sharing_disclosure.len(),
        no_relay: no_relay.len(),
        no_way: no_way.len(),
        said: said.len() + usize::from(no_address),
        keys: key_lines,
    };
    let mut layout = ServePickerLayout::of(needs_with_keys(keys.len()));
    // In narrow viewports where a focused row's error/notes would be clipped by
    // the extra direct-way key legend, drop the optional legend from the footer
    // (the `n`/`m` bindings still work) so the refusal/notes stay intact.
    if !direct_extras_keys.is_empty()
        && overlay.direct_extra_prompt().is_none()
        && layout.ways < focused_way + statement + focused_notes
    {
        let compact = wrapped_lines(
            &build_keys(if ways.selected.extras.is_empty() {
                ""
            } else {
                " · e edit · x remove · p share hostname"
            }),
            content_width,
            theme.text.subdued,
        );
        if compact.len() < keys.len() {
            keys = compact;
            layout = ServePickerLayout::of(needs_with_keys(keys.len()));
        }
    }

    if layout.grant && layout.sharing_disclosure {
        overlay.drew_disclosure();
    }
    if statement > 0 {
        // The row the key acts on is never left out of the window, however it
        // came to stand there.
        overlay.reveal_focus();
    }
    if !statement_fits && let Some(row) = rows.get_mut(selected) {
        row.statement.clear();
        row.notes.clear();
    }
    let groups = rows.into_iter().map(ServeRowLines::into_lines);
    let mut groups = groups.collect::<Vec<_>>();
    // What is said beneath a statement gives way to it, so the row the keys are
    // on is never taller than the Rows it has.
    if let Some(group) = groups.get_mut(selected) {
        group.truncate(layout.ways);
    }
    let entries = groups
        .iter()
        .map(|group| WindowEntry::focusable(group.len()))
        .collect::<Vec<_>>();
    let shown = overlay
        .window()
        .settle(&entries, layout.ways, Some(selected));
    if layout.shows_statement(&entries, &shown, selected)
        && state.serve_overlay_has_the_keys()
        && let Some(way) = candidates[selected].single_way()
    {
        overlay.drew_statement(way);
    }

    let mut lines = Vec::new();
    if layout.turned_on {
        lines.extend(turned_on);
    }
    if layout.heading {
        lines.push(Line::styled(
            "Choose invite addresses",
            theme.text.primary.add_modifier(Modifier::BOLD),
        ));
    }
    if layout.listener {
        lines.extend(listener);
    }
    lines.extend(
        groups
            .into_iter()
            .skip(shown.start)
            .take(shown.len())
            .flatten()
            .take(layout.ways),
    );
    if layout.no_relay {
        lines.extend(no_relay);
    }
    if layout.grant {
        lines.extend(access);
    }
    if layout.sharing_disclosure {
        lines.extend(sharing_disclosure);
    }
    if layout.no_way {
        lines.extend(no_way);
    }
    if layout.said {
        if no_address {
            lines.push(Line::styled(
                "No non-loopback addresses found",
                theme.feedback.error,
            ));
        }
        lines.extend(said);
    }
    lines.extend(too_small.into_iter().take(layout.too_small));
    if layout.keys {
        lines.extend(keys);
    }
    lines
}

fn note_style(note: &ListNote, theme: &Theme) -> Style {
    if note.failed {
        theme.feedback.error
    } else {
        theme.text.subdued
    }
}

/// The Rows of a way an Invite may offer: its name, what must be said on it
/// before its action can be taken, and whatever else is said of it, in the order
/// they give way to a box too short for them.
struct ServeRowLines {
    way: Vec<Line<'static>>,
    statement: Vec<Line<'static>>,
    notes: Vec<Line<'static>>,
}

impl ServeRowLines {
    fn into_lines(self) -> Vec<Line<'static>> {
        let mut lines = self.way;
        lines.extend(self.statement);
        lines.extend(self.notes);
        lines
    }
}

/// A way an Invite may offer, marked offered or left out — or, for a Relay
/// an Invite cannot offer, marked so and saying why — and all else its row says
/// beneath it, each wrapped whole.
fn serve_candidate_lines(
    candidate: &CandidateWay,
    selected: bool,
    width: u16,
    theme: &Theme,
) -> ServeRowLines {
    let marker = match (candidate.withheld, candidate.chosen) {
        (_, true) => "[x] ",
        (Some(_), false) => "[-] ",
        (None, false) => "[ ] ",
    };
    let style = if selected {
        theme.selection.focused
    } else if candidate.withheld.is_some() {
        theme.text.subdued
    } else {
        theme.text.primary
    };
    let way = way_lines(
        marker,
        &candidate.label(),
        candidate.withheld.map(|withheld| withheld.brief()),
        width,
        style,
    );
    let indent = " ".repeat(marker.width());
    let room = width.saturating_sub(u16::try_from(marker.width()).unwrap_or(u16::MAX));
    let beneath = |text: &str, style: Style| {
        TextLayout::new(text, room)
            .rows()
            .map(|row| Line::styled(format!("{indent}{}", row.text), style))
            .collect::<Vec<_>>()
    };
    ServeRowLines {
        way,
        statement: candidate
            .statement()
            .map_or_else(Vec::new, |statement| beneath(statement, theme.text.subdued)),
        notes: candidate
            .notes
            .iter()
            .flat_map(|note| beneath(&note.text, note_style(note, theme)))
            .collect(),
    }
}

fn render_numeric_editor(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let editor = state
        .settings_panel
        .numeric_editor()
        .expect("the numeric editor is open when it is rendered");
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(44),
        main.height.saturating_sub(2).min(6),
    );
    let lines = vec![
        Line::styled(editor.label, theme.text.subdued),
        Line::styled(format!("› {}", editor.input), theme.form_field.text),
        Line::styled(editor.error.unwrap_or(""), theme.feedback.error),
        Line::styled("Enter apply · Esc cancel", theme.text.subdued),
    ];
    render_overlay_box(
        frame,
        state,
        SelectionSurface::NumericEditor,
        area,
        lines,
        " Number ",
        theme,
    );
}

/// The list editor over the settings panel: what the list holds above its
/// rows — every entry, then the row a new one is added at — and why the last
/// save pinned nothing and the keys beneath, Tab among them where the
/// entries name directories the Directory Browser may choose. The rows are
/// windowed over the room the view leaves, keeping focus in view, and the
/// focused row shows the end of a long entry, which is where typing lands.
fn render_list_editor(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let editor = state
        .settings_panel
        .list_editor()
        .expect("the list editor is open when it is rendered");
    let rows = editor.entries.len().saturating_add(1);
    let wanted = u16::try_from(rows.saturating_add(5)).unwrap_or(u16::MAX);
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(64),
        wanted.min(main.height.saturating_sub(2)),
    );
    let content_width = usize::from(area.width.saturating_sub(2));
    let capacity = usize::from(area.height.saturating_sub(2)).saturating_sub(3);
    let mut lines = vec![Line::styled(
        truncate_to_width(editor.label, content_width),
        theme.text.subdued,
    )];
    let (first, rows) = editor.shown_rows(content_width, capacity, theme);
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    for offset in 0..rows.len() {
        editor.targets.record_row(
            inner,
            inner.y + (lines.len() + offset) as u16,
            first + offset,
        );
    }
    lines.extend(rows);
    lines.push(Line::styled(
        truncate_to_width(editor.error.unwrap_or(""), content_width),
        theme.feedback.error,
    ));
    let browse = if editor.names_directories {
        " · Tab browse"
    } else {
        ""
    };
    let keys = format!("↑↓ move{browse} · Ctrl+D remove · Enter save · Esc cancel");
    lines.push(Line::styled(
        truncate_to_width(&keys, content_width),
        theme.text.subdued,
    ));
    render_overlay_box(
        frame,
        state,
        SelectionSurface::ListEditor,
        area,
        lines,
        " List ",
        theme,
    );
}

/// The text editor over the settings panel: what the text is and how long it
/// runs against the most it may, the text itself with the caret in view, why
/// the last save pinned nothing or why the text has no effect, and the keys.
fn render_text_editor(
    frame: &mut Frame<'_>,
    state: &TuiState,
    editor: &TextEditor,
    main: Rect,
    theme: &Theme,
) {
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(76),
        main.height.saturating_sub(2).min(16),
    );
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    let width = usize::from(inner.width);
    let counter = editor.counter();
    let label = truncate_to_width(editor.label(), width.saturating_sub(counter.width() + 1));
    let gap = width.saturating_sub(label.width() + counter.width());
    let mut lines = vec![Line::from(vec![
        Span::styled(label, theme.text.subdued),
        Span::raw(" ".repeat(gap)),
        Span::styled(
            counter,
            if editor.is_too_long() {
                theme.feedback.error
            } else {
                theme.text.subdued
            },
        ),
    ])];
    let room = inner.height.saturating_sub(3);
    let rows = editor.rows(inner.width, room, theme);
    let caret = Position::new(
        inner
            .x
            .saturating_add(rows.caret.1.min(inner.width.saturating_sub(1))),
        inner.y.saturating_add(1).saturating_add(rows.caret.0),
    );
    lines.extend(rows.lines);
    lines.resize(usize::from(room) + 1, Line::default());
    let (said, style) = match (editor.error(), editor.inactive()) {
        (Some(error), _) => (error, theme.feedback.error),
        (None, Some(inactive)) => (inactive, theme.text.subdued),
        (None, None) => ("", theme.text.subdued),
    };
    lines.push(Line::styled(truncate_to_width(said, width), style));
    lines.push(Line::styled(
        truncate_to_width(
            if editor.single_line() {
                "Enter save · Esc cancel"
            } else {
                "Enter save · Shift+Enter or Ctrl+J new line · Esc cancel"
            },
            width,
        ),
        theme.text.subdued,
    ));
    render_overlay_box(
        frame,
        state,
        SelectionSurface::TextEditor,
        area,
        lines,
        " Text ",
        theme,
    );
    if room > 0 {
        frame.set_cursor_position(caret);
        state.caret.place(caret);
    }
}

/// The ACP Registry browser: a search line, a banner where the catalog is
/// offline or could not be read, the entries — those this machine runs first,
/// badged where installed, each being installed with a Spinner of its own,
/// those it cannot run dimmed at the foot — and the keys. A box wide enough
/// details the focused entry in a pane beside them; a narrow one says what
/// matters of it beneath the list.
fn render_registry_browser(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let view = state
        .registry_browser
        .view(state.provider_inventory.latest());
    let split = SplitBox::fits(main).then(|| {
        let area = SplitBox::area(main, MODEL_PICKER_SPLIT_HEIGHT);
        SplitBox::new(area, SplitBox::inner(area), MODEL_PICKER_SPLIT_LIST)
    });
    let area = split.as_ref().map_or_else(
        || {
            centered_rect(
                main,
                main.width.saturating_sub(4).min(76),
                main.height.saturating_sub(2).min(18),
            )
        },
        |split| split.area,
    );
    let list_area = split
        .as_ref()
        .map_or_else(|| SplitBox::inner(area), |split| split.list);
    let width = usize::from(list_area.width);
    let height = usize::from(list_area.height);
    let focused = view.focus.and_then(|focus| view.entries.get(focus));
    let mut lines = vec![Line::styled(
        picker_search_line(view.query, width),
        theme.text.subdued,
    )];
    // The wall clock is the Application's, which tests inject, so what the
    // banner says of the catalog's age is read deterministically.
    let now = state.session_now().0;

    let banner = view.banner.as_ref().map(|banner| match banner {
        RegistryBanner::Reading => ("Reading the ACP registry…".to_owned(), theme.text.subdued),
        RegistryBanner::Offline { fetched_at_millis } => (
            format!(
                "Offline — showing cached registry, read {} · Ctrl+R refresh",
                shaman_client_model::provider_management::read_ago(*fetched_at_millis, now)
            ),
            theme.feedback.warning,
        ),
        RegistryBanner::Failed(error) => (
            format!(
                "{} · Ctrl+R retry",
                shaman_client_model::provider_management::registry_read_failed_words(error, false)
            ),
            theme.feedback.error,
        ),
        RegistryBanner::RefreshFailed(error) => (
            shaman_client_model::provider_management::registry_read_failed_words(error, true),
            theme.feedback.warning,
        ),
    });
    if let Some((banner, style)) = banner {
        lines.push(Line::styled(truncate_to_width(&banner, width), style));
    }
    // What a narrow box says of the focused entry beneath the list, where a
    // wide one has its pane.
    let strip = if split.is_none() {
        focused
            .map(|entry| registry_entry_strip(entry, width, theme))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let said = view
        .said
        .map(|said| Line::styled(truncate_to_width(said, width), theme.feedback.warning));
    let footer_rows = 1 + strip.len() + usize::from(said.is_some());
    let capacity = height.saturating_sub(lines.len() + footer_rows);
    let shown = view
        .window
        .settle_rows(view.entries.len(), capacity, view.focus);
    for (index, entry) in view
        .entries
        .iter()
        .enumerate()
        .skip(shown.start)
        .take(shown.len())
    {
        lines.push(registry_entry_line(
            entry,
            Some(index) == view.focus,
            state.spinner_frame,
            width,
            theme,
        ));
    }
    if view.entries.is_empty() && view.banner.is_none() {
        lines.push(Line::styled("No providers found", theme.text.subdued));
    }
    lines.resize(
        height.saturating_sub(footer_rows).max(lines.len()),
        Line::default(),
    );
    lines.extend(strip);
    lines.extend(said);
    lines.push(Line::styled(
        truncate_to_width(
            "Type to search · Enter install · Tab channel · Ctrl+R refresh · Esc close",
            width,
        ),
        theme.text.subdued,
    ));
    clear_over(frame, state, area);
    frame.render_widget(titled_overlay_block(" ACP registry ", theme), area);
    frame.render_widget(Paragraph::new(lines), list_area);
    let Some(split) = split else {
        record_overlay_selection(frame, state, area, SelectionSurface::RegistryBrowser, true);
        return;
    };
    let pane_content = split.pane_content();
    let pane = focused.map(|entry| registry_entry_pane(entry, pane_content.width, theme));
    let (pane_lines, pane_wrapped) = pane.map_or_else(Default::default, |mut pane| {
        pane.fit(usize::from(pane_content.height), theme);
        (pane.lines, pane.wrapped)
    });
    split.draw_pane(frame, pane_lines, false, theme);
    split.record_selection(
        frame,
        state,
        SelectionSurface::RegistryBrowser,
        SplitWrapped {
            list: &[],
            pane: &pane_wrapped,
        },
        &[],
    );
}

/// One entry of the ACP Registry browser on its row: its name and version,
/// then whatever badges it — installed, an update, an install under way or
/// failed, quarantine — the row dimmed where this machine cannot run it.
fn registry_entry_line(
    entry: &RegistryEntryView<'_>,
    focused: bool,
    spinner_frame: usize,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let marker = if focused { "› " } else { "  " };
    let mut badges = Vec::new();
    match entry.install {
        Some(RegistryInstallState::Installing) => {
            badges.push(format!("{} installing", spinner::frame(spinner_frame / 3)));
        }
        Some(RegistryInstallState::Installed { .. }) => badges.push("installed".to_owned()),
        Some(RegistryInstallState::Failed(_)) => badges.push("install failed".to_owned()),
        None => {
            if let Some(badge) = entry.badge {
                badges.push(badge.label().to_owned());
            }
        }
    }
    if entry.entry.quarantine_reason.is_some() {
        badges.push("quarantined".to_owned());
    }
    if !entry.entry.platform_supported {
        badges.push("not available here".to_owned());
    }
    let badges = if badges.is_empty() {
        String::new()
    } else {
        format!(" · {}", badges.join(" · "))
    };
    let text = format!(
        "{marker}{} v{}{badges}",
        entry.entry.name, entry.entry.version
    );
    let style = match (focused, entry.entry.platform_supported) {
        (true, _) => theme.selection.focused,
        (false, false) => theme.text.subdued,
        (false, true) => theme.text.primary,
    };
    Line::styled(truncate_to_width(&text, width), style)
}

/// What a narrow ACP Registry browser says of the focused entry beneath its
/// list: the channel it installs through, and whatever asks something of the
/// reader before installing it.
fn registry_entry_strip(
    entry: &RegistryEntryView<'_>,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(channel) = entry.channel {
        let cycle = if entry.entry.available_channels.len() > 1 {
            " (Tab to change)"
        } else {
            ""
        };
        let unverified = if entry.checksum_unverified() {
            format!(" · {UNVERIFIED_CHECKSUM}")
        } else {
            String::new()
        };
        lines.push(Line::styled(
            truncate_to_width(&format!("Channel: {channel}{cycle}{unverified}"), width),
            theme.text.subdued,
        ));
    }
    if let Some(warning) = registry_entry_warning(entry) {
        let wrapped = WrappedText::new(&warning, "", u16::try_from(width).unwrap_or(u16::MAX));
        lines.extend(wrapped.lines(theme.feedback.warning));
    }
    lines
}

/// What asks something of the reader about an entry before they install it:
/// a quarantine to confirm, a platform this machine is not, or why its
/// install failed.
fn registry_entry_warning(entry: &RegistryEntryView<'_>) -> Option<String> {
    use shaman_client_model::provider_management::{
        RegistryEntryState, UNSUPPORTED_PLATFORM, plain_text, quarantine_question,
    };
    if let Some(RegistryInstallState::Failed(words)) = entry.install {
        return Some(words.clone());
    }
    if !entry.entry.platform_supported {
        return Some(UNSUPPORTED_PLATFORM.to_owned());
    }
    let reason = entry.entry.quarantine_reason.as_deref()?;
    Some(match entry.state {
        RegistryEntryState::Armed(act) => quarantine_question(act, reason, "Press Enter"),
        _ => format!("Quarantined: {}", plain_text(reason)),
    })
}

/// The pane a wide ACP Registry browser details the focused entry in.
fn registry_entry_pane<'a>(
    entry: &RegistryEntryView<'a>,
    width: u16,
    theme: &Theme,
) -> DrawnPane<'a> {
    let mut pane = DrawnPane::default();
    pane.line(
        &entry.entry.name,
        width,
        theme.text.primary.add_modifier(Modifier::BOLD),
    );
    pane.line(
        &format!("{} · v{}", entry.entry.id, entry.entry.version),
        width,
        theme.text.subdued,
    );
    if let Some(warning) = registry_entry_warning(entry) {
        pane.blank();
        pane.line(&warning, width, theme.feedback.warning);
    }
    pane.blank();
    pane.wrap(&entry.entry.description, "", width, theme.text.primary);
    pane.blank();
    if let Some(channel) = entry.channel {
        let others = entry
            .entry
            .available_channels
            .iter()
            .filter(|offered| **offered != channel)
            .map(|offered| offered.as_str())
            .collect::<Vec<_>>();
        let others = if others.is_empty() {
            String::new()
        } else {
            format!(" (Tab for {})", others.join(", "))
        };
        pane.line(
            &format!("Channel   {channel}{others}"),
            width,
            theme.text.primary,
        );
    }
    if entry.checksum_unverified() {
        pane.line(
            &format!(
                "Checksum  {UNVERIFIED_CHECKSUM}: the ACP registry publishes none for this download"
            ),
            width,
            theme.text.subdued,
        );
    }
    match (&entry.install, &entry.entry.installed_version) {
        (
            Some(RegistryInstallState::Installed {
                version,
                checksum_unverified,
            }),
            _,
        ) => {
            let unverified = if *checksum_unverified {
                format!(" · {UNVERIFIED_CHECKSUM}")
            } else {
                String::new()
            };
            pane.line(
                &format!("Installed v{version}{unverified}"),
                width,
                theme.text.primary,
            );
        }
        (_, Some(version)) => {
            pane.line(&format!("Installed v{version}"), width, theme.text.primary);
        }
        _ => {}
    }
    if let Some(website) = &entry.entry.website {
        pane.line(&format!("Website   {website}"), width, theme.text.subdued);
    }
    if let Some(repository) = &entry.entry.repository {
        pane.line(
            &format!("Source    {repository}"),
            width,
            theme.text.subdued,
        );
    }
    pane
}

/// The manual ACP form: each field on a row of its own beneath its label,
/// the arguments and environment as list editors, the environment's values
/// masked until revealed, what the draft or the Server refused beside the
/// field at fault, and the Save row and keys at the foot. A form taller than
/// the screen keeps its foot and scrolls the fields above it, so the field or
/// row focus stands on is always in view.
fn render_manual_form(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let Some(form) = state.manual_form.view() else {
        return;
    };
    let width_cells = main.width.saturating_sub(4).min(72);
    let width = usize::from(width_cells.saturating_sub(2));
    let field_style = |focused: bool| {
        if focused {
            theme.selection.focused
        } else {
            theme.form_field.text
        }
    };
    let refusal = |field: ManualField| {
        form.refusal
            .filter(|(refused, _)| *refused == field)
            .map(|(_, message)| {
                Line::styled(truncate_to_width(message, width), theme.feedback.error)
            })
    };
    let mut body = Vec::new();
    // The lines of the body focus stands on, which the window keeps in view.
    let mut focused_lines = 0..0;
    let mut text_field =
        |body: &mut Vec<Line<'static>>, field: ManualField, value: &str, hint: &str| {
            let focused = form.focus == FormRow::Field(field);
            let start = body.len();
            body.push(Line::styled(field.label(), theme.text.subdued));
            let locked = field == ManualField::Id && form.locked_id;
            let shown = if value.is_empty() && !focused {
                hint.to_owned()
            } else {
                value.to_owned()
            };
            let marker = if focused { "› " } else { "  " };
            let suffix = if locked { "  (locked)" } else { "" };
            let style = if locked || (value.is_empty() && !focused) {
                theme.text.subdued
            } else {
                field_style(focused)
            };
            body.push(Line::styled(
                truncate_from_left_to_width(&format!("{marker}{shown}{suffix}"), width),
                style,
            ));
            body.extend(refusal(field));
            if focused {
                focused_lines = start..body.len();
            }
        };
    text_field(
        &mut body,
        ManualField::Id,
        form.id,
        "lowercase letters, digits, - and _",
    );
    text_field(
        &mut body,
        ManualField::DisplayName,
        form.display_name,
        "optional",
    );
    text_field(
        &mut body,
        ManualField::Command,
        form.command,
        "an absolute path, ~/…, or a name found on PATH",
    );
    let mut list = |body: &mut Vec<Line<'static>>, field: ManualField, view: ListEditorView<'_>| {
        let start = body.len();
        body.extend(view.rows(width, view.entries.len() + 1, theme));
        let mut end = start + view.focus + 1;
        if let Some(error) = view.error {
            body.push(Line::styled(
                truncate_to_width(error, width),
                theme.feedback.error,
            ));
            end = body.len();
        }
        if form.focus == FormRow::Field(field) {
            focused_lines = start + view.focus..end;
        }
    };
    body.push(Line::styled(
        ManualField::Arguments.label(),
        theme.text.subdued,
    ));
    list(&mut body, ManualField::Arguments, form.args);
    let reveal = if form.reveal { "shown" } else { "masked" };
    body.push(Line::styled(
        format!("{} ({reveal} · Ctrl+R)", ManualField::Environment.label()),
        theme.text.subdued,
    ));
    let env_view = ListEditorView {
        entries: &form.env,
        ..form.env_view
    };
    list(&mut body, ManualField::Environment, env_view);
    body.extend(refusal(ManualField::Environment));

    let mut foot = vec![Line::default()];
    if let Some(error) = form.error {
        foot.push(Line::styled(
            truncate_to_width(error, width),
            theme.feedback.error,
        ));
    }
    let save = if form.saving { "Saving…" } else { "Save" };
    let focused = form.focus == FormRow::Save;
    foot.push(Line::styled(
        format!("{}{save}", if focused { "› " } else { "  " }),
        field_style(focused),
    ));
    foot.push(Line::styled(
        truncate_to_width(
            "↑↓ move · Ctrl+D remove row · Ctrl+S save · Esc cancel",
            width,
        ),
        theme.text.subdued,
    ));
    let wanted = body.len() + foot.len() + 2;
    let height = wanted.min(usize::from(main.height.saturating_sub(2)));
    let room = height.saturating_sub(2 + foot.len());
    let first = manual_form_window(body.len(), room, focused_lines);
    let mut lines = body.into_iter().skip(first).take(room).collect::<Vec<_>>();
    lines.extend(foot);
    let area = centered_rect(main, width_cells, u16::try_from(height).unwrap_or(u16::MAX));
    let title = format!(" {} ", form.title);
    render_overlay_box(
        frame,
        state,
        SelectionSurface::ManualForm,
        area,
        lines,
        &title,
        theme,
    );
}

/// The first of `rows` lines a window `room` lines tall shows: the top while
/// they fit, else as far down as keeps `focused` — the lines focus stands on
/// — in view, their start first where they are taller than the window.
fn manual_form_window(rows: usize, room: usize, focused: std::ops::Range<usize>) -> usize {
    if rows <= room {
        return 0;
    }
    focused
        .end
        .saturating_sub(room)
        .min(focused.start)
        .min(rows - room)
}

fn render_session_picker(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(72),
        main.height.saturating_sub(2).min(12),
    );
    let content_width = area.width.saturating_sub(2);
    let content_height = area.height.saturating_sub(2);
    let mut lines = Vec::with_capacity(usize::from(content_height));
    let shows_search_and_footer = content_height >= 3;
    let error_in_title = content_height <= 3
        && !state.session_picker.is_loading()
        && state.session_picker.error().is_some();
    if shows_search_and_footer {
        lines.push(Line::styled(
            picker_search_line(state.session_picker.query(), usize::from(content_width)),
            theme.text.subdued,
        ));
    }
    if let Some(error) = state.session_picker.error()
        && !error_in_title
        && lines.len() < usize::from(content_height)
    {
        lines.push(Line::styled(
            truncate_to_width(&format!("Error: {error}"), usize::from(content_width)),
            theme.feedback.error,
        ));
    }
    if state.session_picker.is_loading() && lines.len() < usize::from(content_height) {
        lines.push(Line::styled("Loading sessions…", theme.text.subdued));
    } else {
        let current = state.open_session_reference();
        let footer_rows = usize::from(shows_search_and_footer);
        let row_capacity = usize::from(content_height).saturating_sub(lines.len() + footer_rows);
        let now = SessionTimestamp::now().0;
        let inner = area.inner(ratatui::layout::Margin::new(1, 1));
        let first = inner.y + lines.len() as u16;
        let rows = state
            .session_picker
            .visible_rows(row_capacity, current)
            .enumerate()
            .map(|(offset, row)| {
                state.session_picker.targets().record_row(
                    inner,
                    first + offset as u16,
                    row.reference.clone(),
                );
                session_picker_row_line(row, usize::from(content_width), now, theme, state)
            })
            .collect::<Vec<_>>();
        if rows.is_empty() && lines.len() < usize::from(content_height).saturating_sub(footer_rows)
        {
            lines.push(Line::styled("No sessions found", theme.text.subdued));
        } else {
            lines.extend(rows);
        }
    }
    if shows_search_and_footer && lines.len() < usize::from(content_height) {
        let scope = state
            .session_picker
            .scope()
            .label(&|origin, path| state.workspace_name(origin, path));
        let status = if state.session_picker.is_attaching() {
            "Attaching…"
        } else if state.session_picker.is_deleting() {
            "Deleting…"
        } else {
            "Ctrl+A scope · Enter attach · Ctrl+D delete · Esc close"
        };
        lines.push(Line::styled(
            truncate_to_width(&format!("{scope} · {status}"), usize::from(content_width)),
            theme.text.subdued,
        ));
    }
    let title = if error_in_title {
        format!(
            " Sessions · Error: {} ",
            state
                .session_picker
                .error()
                .expect("error title requires a picker error")
        )
    } else {
        " Sessions ".to_owned()
    };
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(title, theme)),
        area,
    );
    record_overlay_selection(frame, state, area, SelectionSurface::Sessions, true);
}

/// The Worktree Selector: a centered box over the Landing that says where the
/// next Session stands today on a line of its own, then offers a new Worktree
/// ahead of every Worktree the Repository already has, each named by its
/// Checkout State and where it stands. Opened for a Move it says the same of
/// the Session, and goes on to the ways out to another Workspace or directory.
fn render_worktree_picker(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let picker = state.model.worktree_picker();
    let view = &state.worktree_picker;
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(88),
        main.height.saturating_sub(2).min(14),
    );
    let capacity = usize::from(area.height.saturating_sub(2));
    let width = usize::from(area.width.saturating_sub(2));
    let mut lines = Vec::new();
    if let Some(preview) = &picker.removal {
        let paths = state.paths_for(state.model.worktree_picker_origin());
        let reading = super::worktree_picker::CheckoutRemovalReading::of(
            preview,
            state.model.worktree_picker_origin(),
            paths.as_ref(),
            picker.loading,
        );
        lines.push(Line::styled(reading.heading, theme.text.primary));
        lines.push(Line::raw(reading.location));
        lines.push(Line::raw(reading.sessions));
        if let Some(pending) = reading.pending_moves {
            lines.push(Line::raw(pending));
        }
        lines.push(Line::raw(reading.files));
        if let Some(warning) = reading.ignored_warning {
            lines.push(Line::raw(warning));
        }
        if let Some(lock) = reading.lock {
            lines.push(Line::raw(lock));
        }
        if let Some(submodules) = reading.submodules_warning {
            lines.push(Line::raw(submodules));
        }
        lines.push(Line::raw(reading.branch));
        lines.push(Line::raw(if reading.removing {
            "Removing…"
        } else if let Some(blocked) = reading.blocked {
            if blocked.starts_with("Working") {
                "Working sessions block removal · Esc cancel"
            } else {
                "A pending move blocks removal · Esc cancel"
            }
        } else if reading.requires_force {
            "F Force remove · Esc cancel"
        } else {
            "Enter Remove · Esc cancel"
        }));
    } else if picker.loading {
        lines.push(Line::styled("Loading worktrees…", theme.text.subdued));
    } else if picker.context.is_some() || picker.offers_elsewhere() {
        let mut rows = Vec::new();
        if let Some(context) = &picker.context {
            let presentation = context
                .workspace
                .repository
                .as_ref()
                .map(|repository| repository.presentation_path());
            let heading = picker
                .current_heading(
                    state.model.worktree_picker_origin(),
                    state.model.checkouts_and_paths(),
                )
                .unwrap_or_default();
            lines.push(Line::styled(
                truncate_to_width(&heading, width),
                theme.text.subdued,
            ));
            if picker.offers_worktrees() {
                let reason = context
                    .workspace
                    .repository
                    .as_ref()
                    .map(|r| &r.capabilities.create_checkout);
                rows.push(match reason {
                    Some(crate::protocol::SourceControlCapability::Available) => {
                        "New worktree".to_owned()
                    }
                    Some(crate::protocol::SourceControlCapability::Unsupported { reason }) => {
                        format!("New worktree unavailable · {reason}")
                    }
                    None => "New worktree unavailable · no repository".to_owned(),
                    Some(crate::protocol::SourceControlCapability::Unknown) => {
                        "New worktree unavailable".to_owned()
                    }
                });
                if picker.offers_pull_requests() {
                    rows.push("Checkout pull request…".to_owned());
                }
                rows.extend(context.checkouts.iter().map(|checkout| {
                    let marker = if picker.current_checkout() == Some(&checkout.association.id) {
                        "* "
                    } else {
                        ""
                    };
                    let location = state.worktree_location(
                        state.model.worktree_picker_origin(),
                        &checkout.association.root,
                        presentation,
                    );
                    match CheckoutStateLabel::read_in(checkout, CheckoutStateForm::Choosing) {
                        Some(label) => format!("{marker}{} · {location}", label.text()),
                        None => format!("{marker}{location}"),
                    }
                }));
            }
        }
        if picker.offers_elsewhere() {
            rows.push("Another workspace…".to_owned());
            rows.push("Browse…".to_owned());
        }
        let available_rows = capacity.saturating_sub(2).max(1);
        let shown = view
            .window
            .settle_rows(rows.len(), available_rows, Some(picker.selected));
        let inner = area.inner(ratatui::layout::Margin::new(1, 1));
        for (index, row) in rows
            .into_iter()
            .enumerate()
            .skip(shown.start)
            .take(shown.len())
        {
            view.targets
                .record_row(inner, inner.y + lines.len() as u16, index);
            lines.push(Line::styled(
                truncate_to_width(
                    &format!("{} {row}", if index == picker.selected { "›" } else { " " }),
                    width,
                ),
                if index == picker.selected {
                    theme.selection.focused
                } else {
                    theme.text.primary
                },
            ));
        }
        lines.push(Line::styled(
            if picker.offers_removal() {
                "Enter select · d Remove linked worktree · Esc close"
            } else if picker.asks_which() {
                "Enter select · Esc back"
            } else {
                "Enter select · Esc close"
            },
            theme.text.subdued,
        ));
    }
    if let Some(error) = &picker.error {
        lines.truncate(capacity.saturating_sub(1));
        lines.push(Line::styled(
            truncate_to_width(error, width),
            theme.feedback.error,
        ));
    }
    lines.truncate(capacity);
    render_overlay_box(
        frame,
        state,
        SelectionSurface::Worktrees,
        area,
        lines,
        if picker.is_moving() {
            " Move session "
        } else {
            " Worktrees "
        },
        theme,
    );
}

/// How many lines the Workspace Picker gives the focused row's Description,
/// and the least content height it does so at: a box shorter than that keeps
/// its lines for the rows, which matter more than any one row's Description.
const WORKSPACE_DESCRIPTION_ROWS: usize = 2;
const WORKSPACE_DESCRIPTION_MINIMUM_HEIGHT: usize = 8;

fn render_workspace_picker(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let picker = state.model.workspace_picker();
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(72),
        main.height
            .saturating_sub(2)
            .max(4)
            .min(main.height)
            .min(14),
    );
    let content_width = usize::from(area.width.saturating_sub(2));
    let content_height = usize::from(area.height.saturating_sub(2));
    let mut lines = Vec::with_capacity(content_height);
    let shows_search = content_height >= 3;
    let shows_footer = content_height >= 2;
    let description_rows = if content_height >= WORKSPACE_DESCRIPTION_MINIMUM_HEIGHT {
        WORKSPACE_DESCRIPTION_ROWS
    } else {
        0
    };
    if shows_search {
        lines.push(Line::styled(
            picker_search_line(picker.query(), content_width),
            theme.text.subdued,
        ));
    }
    for error in [picker.error(), picker.refusal()].into_iter().flatten() {
        if lines.len() < content_height {
            lines.push(Line::styled(
                truncate_to_width(&format!("Error: {error}"), content_width),
                theme.feedback.error,
            ));
        }
    }
    if picker.is_loading() && lines.len() < content_height {
        lines.push(Line::styled("Loading workspaces…", theme.text.subdued));
    } else {
        let footer_rows = usize::from(shows_footer);
        let capacity = content_height.saturating_sub(lines.len() + footer_rows + description_rows);
        let visible_rows = state.workspace_picker.visible_rows(picker, capacity);
        let content_x = area.x.saturating_add(1);
        let content_y = area.y.saturating_add(1);
        let row_columns =
            content_x..content_x.saturating_add(u16::try_from(content_width).unwrap_or(u16::MAX));
        let rows = visible_rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let unavailable = matches!(
                    &row.kind,
                    WorkspacePickerRowKind::Workspace(workspace) if workspace.unavailable.is_some()
                );
                let style = if row.selected {
                    theme.selection.focused
                } else if unavailable {
                    theme.text.subdued
                } else {
                    theme.text.primary
                };
                let row_y =
                    content_y.saturating_add(u16::try_from(lines.len() + index).unwrap_or(0));
                state
                    .workspace_picker
                    .record_row(row_y, row_columns.clone(), &row.kind);
                let marker = if row.selected { "› " } else { "  " };
                match &row.kind {
                    WorkspacePickerRowKind::Browse => {
                        let show_icons = state.settings().appearance.show_icons;
                        let label =
                            icon_label(show_icons, NF_FA_FOLDER_TREE, "Browse directories…");
                        Line::styled(
                            truncate_to_width(&format!("{marker}{label}"), content_width),
                            style,
                        )
                    }
                    WorkspacePickerRowKind::Workspace(workspace) => workspace_picker_row_line(
                        marker,
                        workspace,
                        content_width,
                        state,
                        style,
                        theme,
                    ),
                }
            })
            .collect::<Vec<_>>();
        if rows.is_empty() && lines.len() < content_height.saturating_sub(footer_rows) {
            lines.push(Line::styled("No workspaces found", theme.text.subdued));
        } else {
            lines.extend(rows);
        }
        if description_rows > 0 {
            let description = picker
                .selected_description()
                .filter(|_| !picker.description_editor_is_open())
                .unwrap_or_default();
            let mut described =
                workspace_description_lines(&description, content_width, description_rows);
            described.resize(description_rows, String::new());
            lines.extend(
                described
                    .into_iter()
                    .map(|line| Line::styled(line, theme.text.subdued)),
            );
        }
    }
    if shows_footer && lines.len() < content_height {
        let footer = super::workspace_picker::WorkspacePickerView::footer_hint(
            picker,
            state.reading_move_workspace(),
            content_width,
        );
        lines.push(Line::styled(
            truncate_to_width(footer, content_width),
            theme.text.subdued,
        ));
    }
    render_overlay_box(
        frame,
        state,
        SelectionSurface::Workspaces,
        area,
        lines,
        " Workspaces ",
        theme,
    );
}

/// The Directory Browser: the path field naming the tree's root, beneath it
/// that the root it names is still being read or why it or the reader's
/// choice was refused, the tree itself, and the keys it answers. A tree wants
/// height, so it stands taller than the other pickers.
fn render_directory_browser(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let browser = state.model.directory_browser();
    let view = &state.directory_browser;
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(80),
        main.height
            .saturating_sub(2)
            .max(4)
            .min(main.height)
            .min(24),
    );
    let content_width = usize::from(area.width.saturating_sub(2));
    let content_height = usize::from(area.height.saturating_sub(2));
    let mut lines = Vec::with_capacity(content_height);
    let shows_field = content_height >= 3;
    let shows_footer = content_height >= 2;
    // The path field's keys take a line of their own above the tree's where
    // the box is tall enough to spare it, and Alt+H with them: like the
    // field, it decides which directories the tree lists, and the tree's own
    // line has no room left for it.
    let shows_field_keys = content_height >= 6;
    if shows_field {
        // A path is read from its end, so a long one gives up its head.
        const LABEL: &str = "Path: ";
        lines.push(Line::styled(
            format!(
                "{LABEL}{}",
                truncate_from_left_to_width(
                    browser.field(),
                    content_width.saturating_sub(LABEL.width())
                )
            ),
            theme.text.subdued,
        ));
        if browser.root_is_loading() {
            lines.push(Line::styled("Loading…", theme.text.subdued));
        }
        for refusal in [browser.root_refusal(), browser.refusal()]
            .into_iter()
            .flatten()
        {
            if lines.len() < content_height {
                lines.push(Line::styled(
                    truncate_to_width(&format!("Error: {refusal}"), content_width),
                    theme.feedback.error,
                ));
            }
        }
    }
    let footer_rows = usize::from(shows_footer) + usize::from(shows_field_keys);
    let capacity = content_height.saturating_sub(lines.len() + footer_rows);
    // The root goes by its name in the Server's own path syntax, or as the
    // drive list where it is that; every other row by the name the Server
    // listed it under.
    let root_name = if browser.stands_on_drive_list() {
        "Drives".to_owned()
    } else {
        state.workspace_name(browser.server(), browser.root())
    };
    // One Server's Workspaces mark nothing in another's tree.
    let known = KnownWorkspaces {
        workspaces: state.known_workspaces(),
        current: state
            .model
            .directory_browser_workspace()
            .map(|workspace| &workspace.id),
        show_icons: state.settings().appearance.show_icons,
    };
    // Each directory's row is recorded where it is drawn, so a press lands on
    // the row under it however the window has been scrolled.
    view.record_area(area);
    let content_x = area.x.saturating_add(1);
    let row_columns =
        content_x..content_x.saturating_add(u16::try_from(content_width).unwrap_or(u16::MAX));
    let content_y = area.y.saturating_add(1);
    for row in view.visible_rows(browser, capacity) {
        if let DirectoryBrowserRowKind::Directory { key, .. } = &row.kind {
            let line = content_y.saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
            view.record_row(line, row_columns.clone(), key.clone());
        }
        lines.push(directory_browser_line(
            &row,
            &root_name,
            &known,
            content_width,
            theme,
        ));
    }
    if shows_footer && lines.len() + footer_rows <= content_height {
        // The footer holds the box's last lines however much of the tree is
        // open, so opening and closing rows never moves it.
        lines.resize(content_height - footer_rows, Line::default());
        // Where the keys cannot each be told with what they do, they are
        // named bare rather than some of them cut away.
        let named = |told: &'static str, bare: &'static str| {
            let footer = if told.width() <= content_width {
                told
            } else {
                bare
            };
            Line::styled(truncate_to_width(footer, content_width), theme.text.subdued)
        };
        if shows_field_keys {
            lines.push(named(
                "Type a path · Backspace delete · Tab complete · Alt+H hidden",
                "Type · Backspace · Tab · Alt+H",
            ));
        }
        lines.push(if state.reading_move_workspace() {
            named("Reading that repository… · Esc back", "Reading… · Esc")
        } else {
            named(
                "↑↓ move · Space open/close · → open · ← up · Enter choose · Esc close",
                "↑↓ · Space · → · ← · Enter · Esc",
            )
        });
    }
    render_overlay_box(
        frame,
        state,
        SelectionSurface::DirectoryBrowser,
        area,
        lines,
        " Directory browser ",
        theme,
    );
}

/// What the Client knows of the Landing's Workspaces, which the Directory
/// Browser lays over what the Server read of each directory.
struct KnownWorkspaces<'a> {
    /// As the Client's listings know them, the current one among them.
    workspaces: Vec<crate::protocol::Workspace>,
    current: Option<&'a crate::protocol::WorkspaceId>,
    show_icons: bool,
}

impl KnownWorkspaces<'_> {
    /// The Workspace presented by `directory`, by the Server's own path for
    /// both.
    fn at(&self, directory: &std::path::Path) -> Option<&crate::protocol::Workspace> {
        self.workspaces
            .iter()
            .find(|workspace| workspace.path == directory)
    }
}

/// One Directory Browser row: the focus marker, the indent its depth gives
/// it, and — for a directory — whether it is open, then its name and what is
/// known of it; beneath an open directory, that it is being read or why it
/// cannot be.
fn directory_browser_line(
    row: &DirectoryBrowserRow,
    root_name: &str,
    known: &KnownWorkspaces<'_>,
    width: usize,
    theme: &Theme,
) -> Line<'static> {
    let indent = "  ".repeat(row.depth);
    let (text, style) = match &row.kind {
        DirectoryBrowserRowKind::Directory {
            name,
            key,
            opened,
            focused,
            source_control,
        } => (
            directory_browser_row_text(
                &format!(
                    "{}{indent}{}",
                    if *focused { "› " } else { "  " },
                    if *opened { "▾ " } else { "▸ " },
                ),
                name.as_deref().unwrap_or(root_name),
                key.directory(),
                source_control.as_ref(),
                known,
                width,
            ),
            if *focused {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ),
        DirectoryBrowserRowKind::Loading => (format!("  {indent}Loading…"), theme.text.subdued),
        DirectoryBrowserRowKind::Refused(reason) => {
            (format!("  {indent}Error: {reason}"), theme.feedback.error)
        }
    };
    Line::styled(truncate_to_width(&text, width), style)
}

/// A `directory`'s row after its `lead`: its glyph — its Workspace's Icon
/// where it is one of the Workspaces known there with one, a Repository's
/// glyph where it is a Repository's root or a bare Repository, and the
/// folder's otherwise — then its name. While Icons are hidden the glyph
/// gives way to a word after the name, `[workspace]` or `[repository]` by
/// the same precedence; the folder's says nothing a directory does not
/// already, and leaves none. Then whether it is the current Workspace, said
/// as the Workspace Picker says it; and what the Server read of it: a bare
/// Repository marked as such, or a Worktree root's Checkout State drawn as a
/// Sidebar row draws it in the columns left.
fn directory_browser_row_text(
    lead: &str,
    name: &str,
    directory: &std::path::Path,
    source_control: Option<&crate::protocol::DirectorySourceControl>,
    known: &KnownWorkspaces<'_>,
    width: usize,
) -> String {
    use crate::protocol::{CheckoutKind, DirectorySourceControl};
    let workspace = known.at(directory);
    let compact = width < usize::from(NARROW_TERMINAL_WIDTH);
    let separator = if compact { " " } else { " · " };
    let icon = workspace
        .and_then(|workspace| workspace.icon.as_deref())
        .and_then(shaman_icons::glyph);
    let (glyph, word) = match (icon, source_control) {
        (Some(icon), _) => (icon, Some("[workspace]")),
        (None, None | Some(DirectorySourceControl::Plain)) => (shaman_icons::FOLDER, None),
        (None, Some(_)) => (NF_COD_REPO, Some("[repository]")),
    };
    let mut text = format!("{lead}{}", icon_label(known.show_icons, glyph, name));
    if !known.show_icons
        && let Some(word) = word
    {
        text.push_str(separator);
        text.push_str(word);
    }
    if workspace.is_some_and(|workspace| Some(&workspace.id) == known.current) {
        text.push_str(separator);
        text.push_str(current_workspace_mark(compact));
    }
    let (kind, revision) = match source_control {
        None | Some(DirectorySourceControl::Plain) => return truncate_to_width(&text, width),
        Some(DirectorySourceControl::BareRepository) => {
            text.push_str(separator);
            text.push_str("[bare]");
            return truncate_to_width(&text, width);
        }
        Some(DirectorySourceControl::RepositoryRoot { revision }) => (CheckoutKind::Main, revision),
        Some(DirectorySourceControl::LinkedWorktreeRoot { revision }) => {
            (CheckoutKind::Linked, revision)
        }
        Some(DirectorySourceControl::Unknown) => return truncate_to_width(&text, width),
    };
    text.push_str(separator);
    let reading = CheckoutStateReading {
        kind,
        revision: revision.as_ref(),
    };
    let left = width.saturating_sub(text.width());
    text.push_str(&reading.drawn_in_a_sidebar_row(left, known.show_icons));
    truncate_to_width(&text, width)
}

/// The focused Workspace's Description as the picker draws it beneath its
/// rows: indented to stand under the names, wrapped by word over at most
/// `rows` lines, and cut with an ellipsis where it runs longer than they hold.
fn workspace_description_lines(description: &str, width: usize, rows: usize) -> Vec<String> {
    const INDENT: &str = "  ";
    if description.is_empty() || rows == 0 {
        return Vec::new();
    }
    let text_width = width.saturating_sub(INDENT.width());
    let layout = TextLayout::new(description, u16::try_from(text_width).unwrap_or(u16::MAX));
    let laid_out = layout.rows().collect::<Vec<_>>();
    laid_out
        .iter()
        .take(rows)
        .enumerate()
        .map(|(index, row)| {
            let shown = if index + 1 == rows && laid_out.len() > rows {
                // The last line the picker has room for carries the rest of
                // the Description, so it is cut at the edge rather than at a
                // word that happened to end the row.
                truncate_to_width(&description[row.start..], text_width)
            } else {
                row.text.trim_end().to_owned()
            };
            format!("{INDENT}{shown}")
        })
        .collect()
}

/// A Workspace Picker row's own context menu: a small anchored box of the
/// items it offers, in the Sidebar row menu's own style —
/// [`render_sidebar_menu`] draws the same box for a Sidebar row.
fn render_workspace_picker_menu(frame: &mut Frame<'_>, state: &TuiState, theme: &Theme) {
    let Some(menu) = state.workspace_picker.menu() else {
        return;
    };
    let items = menu
        .items
        .iter()
        .map(|item| (item.label, menu_item_style(theme, item.selected, false)))
        .collect::<Vec<_>>();
    if let Some(drawn) = render_context_menu(
        frame,
        state,
        theme,
        menu.anchor,
        &items,
        SelectionSurface::WorkspacePickerMenu,
    ) {
        state
            .workspace_picker
            .record_menu_geometry(WorkspacePickerMenuGeometry {
                columns: drawn.columns,
                top: drawn.top,
                count: drawn.count,
            });
    }
}

/// The composer's own context menu, in the style of the Sidebar's and the
/// Workspace Picker's row menus.
fn render_composer_menu(frame: &mut Frame<'_>, state: &TuiState, theme: &Theme) {
    let Some(menu) = state.composer_menu.view() else {
        return;
    };
    let items = menu
        .items
        .iter()
        .map(|item| (item.label, menu_item_style(theme, item.selected, false)))
        .collect::<Vec<_>>();
    if let Some(drawn) = render_context_menu(
        frame,
        state,
        theme,
        menu.anchor,
        &items,
        SelectionSurface::ComposerMenu,
    ) {
        state.composer_menu.record_geometry(ComposerMenuGeometry {
            columns: drawn.columns,
            top: drawn.top,
            count: drawn.count,
        });
    }
}

/// Where a context menu's items were drawn: the columns its box holds, the
/// screen row of its first item, and how many items stand beneath it.
struct DrawnMenu {
    columns: std::ops::Range<u16>,
    top: u16,
    count: u16,
}

/// The style one context menu item is drawn in.
fn menu_item_style(theme: &Theme, selected: bool, destructive: bool) -> Style {
    if selected {
        theme.selection.focused
    } else if destructive {
        theme.feedback.error
    } else {
        theme.text.primary
    }
}

/// Draws a context menu: a small box of `items`, each in its own style,
/// anchored at the cell the reader pointed at and pulled back inside the frame
/// where the box would otherwise run off it. Answers where the items stand,
/// or `None` where the frame has no room for the box.
fn render_context_menu(
    frame: &mut Frame<'_>,
    state: &TuiState,
    theme: &Theme,
    anchor: Position,
    items: &[(&str, Style)],
    surface: SelectionSurface,
) -> Option<DrawnMenu> {
    let widest = items
        .iter()
        .map(|(label, _)| label.width())
        .max()
        .unwrap_or_default();
    // The label, a column of padding either side of it, and the box's own two
    // borders; likewise two borders around the items down the box.
    let width = u16::try_from(widest.saturating_add(4)).unwrap_or(u16::MAX);
    let height = u16::try_from(items.len().saturating_add(2)).unwrap_or(u16::MAX);
    let frame_area = frame.area();
    if frame_area.width < width || frame_area.height < height {
        return None;
    }
    let area = Rect {
        x: anchor.x.min(frame_area.right().saturating_sub(width)),
        y: anchor.y.min(frame_area.bottom().saturating_sub(height)),
        width,
        height,
    };
    let lines = items
        .iter()
        .map(|(label, style)| {
            Line::styled(
                pad_to_width(&format!(" {label}"), usize::from(width.saturating_sub(2))),
                *style,
            )
        })
        .collect::<Vec<_>>();
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(theme.border.default)
                .style(theme.surface.overlay),
        ),
        area,
    );
    record_overlay_selection(frame, state, area, surface, true);
    Some(DrawnMenu {
        columns: area.x + 1..area.right().saturating_sub(1),
        top: area.y + 1,
        count: height.saturating_sub(2),
    })
}

/// The Description editor, standing over the Workspace Picker: the Workspace
/// it describes, the Description as written so far — wrapped, with its end
/// kept in view — how much of a Description's length it has used, and the
/// keys that save, clear, and cancel it.
fn render_workspace_description_editor(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    theme: &Theme,
) {
    let Some(editor) = state.model.workspace_picker().description_editor() else {
        return;
    };
    let width = main.width.saturating_sub(4).min(72);
    let content_width = usize::from(width.saturating_sub(2));
    let narrow = content_width < usize::from(NARROW_TERMINAL_WIDTH);
    let prompt = "› ";
    let text_width = content_width.saturating_sub(prompt.width());
    let layout = TextLayout::new(editor.text, u16::try_from(text_width).unwrap_or(u16::MAX));
    let laid_out = layout.rows().collect::<Vec<_>>();
    // The name above and the length and keys below, around as many lines as
    // the text takes — or as the view has left, keeping its end in view.
    let wanted = u16::try_from(laid_out.len().saturating_add(5)).unwrap_or(u16::MAX);
    let area = centered_rect(main, width, wanted.min(main.height.saturating_sub(2)));
    let text_rows = usize::from(area.height.saturating_sub(5)).max(1);
    let shown = laid_out.len().saturating_sub(text_rows);
    let mut lines = vec![Line::styled(
        truncate_to_width(&format!("Describe {}", editor.name), content_width),
        theme.text.subdued,
    )];
    lines.extend(laid_out.iter().skip(shown).enumerate().map(|(index, row)| {
        let lead = if index == 0 { prompt } else { "  " };
        Line::styled(
            format!("{lead}{}", row.text.trim_end()),
            theme.form_field.text,
        )
    }));
    // What the line under the text says, most pressing first: that its Server
    // takes none from this side, why the last save did not land, that one is on
    // its way, how long the Description is
    // as it will be kept — in the error colour once that is past the limit —
    // or, with nothing written, what saving it blank does.
    let over = editor.kept_chars > MAX_WORKSPACE_DESCRIPTION_CHARS;
    let read_only = state.model.access_on(editor.origin).why_not_operated();
    let (status, style) = if let Some(why) = read_only {
        (why, theme.feedback.error)
    } else if let Some(error) = editor.error {
        (error.to_owned(), theme.feedback.error)
    } else if editor.saving {
        ("Saving…".to_owned(), theme.text.subdued)
    } else if editor.kept_chars == 0 {
        (
            "Save it blank to let Shaman describe it".to_owned(),
            theme.text.subdued,
        )
    } else if over {
        (
            format!(
                "{}/{MAX_WORKSPACE_DESCRIPTION_CHARS} · over the limit",
                editor.kept_chars
            ),
            theme.feedback.error,
        )
    } else {
        (
            format!("{}/{MAX_WORKSPACE_DESCRIPTION_CHARS}", editor.kept_chars),
            theme.text.subdued,
        )
    };
    lines.push(Line::styled(
        truncate_to_width(&status, content_width),
        style,
    ));
    lines.push(Line::styled(
        if narrow {
            "Enter save · Esc cancel"
        } else {
            "Enter save · Ctrl+U clear · Esc cancel"
        },
        theme.text.subdued,
    ));
    render_overlay_box(
        frame,
        state,
        SelectionSurface::WorkspaceDescriptionEditor,
        area,
        lines,
        " Description ",
        theme,
    );
}

/// The rename dialog: the field, a line saying how it stands, and — where the
/// Session's Origin offers one — the button asking for a derived proposal,
/// above the keys.
fn render_rename_dialog(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    theme: &Theme,
    truecolor: bool,
) {
    let Some(dialog) = state.rename_dialog.view() else {
        return;
    };
    let width = main.width.saturating_sub(4).min(72);
    let content_width = usize::from(width.saturating_sub(2));
    let narrow = content_width < usize::from(NARROW_TERMINAL_WIDTH);
    let prompt = "› ";
    let text_width = content_width.saturating_sub(prompt.width());
    let layout = TextLayout::new(dialog.text, u16::try_from(text_width).unwrap_or(u16::MAX));
    let laid_out = layout.rows().collect::<Vec<_>>();
    let derive_line = dialog.offered && !dialog.deriving;
    // The status and the keys below, and the derive button where it stands,
    // around as many lines as the text takes — or as the view has left,
    // keeping its end in view.
    let chrome = if derive_line { 5 } else { 4 };
    let wanted = u16::try_from(laid_out.len().saturating_add(chrome)).unwrap_or(u16::MAX);
    let area = centered_rect(main, width, wanted.min(main.height.saturating_sub(2)));
    let text_rows = usize::from(area.height.saturating_sub(chrome as u16)).max(1);
    let shown = laid_out.len().saturating_sub(text_rows);
    let field_style = if dialog.deriving {
        theme.text.subdued
    } else {
        theme.form_field.text
    };
    let mut lines = laid_out
        .iter()
        .skip(shown)
        .enumerate()
        .map(|(index, row)| {
            let lead = if index == 0 { prompt } else { "  " };
            Line::styled(format!("{lead}{}", row.text.trim_end()), field_style)
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        lines.push(Line::styled(prompt, field_style));
    }
    // What the line under the field says, most pressing first: why the last
    // save or proposal did not land, that a proposal or a save is on its way,
    // or how long the Title is as it will be kept — in the error colour once
    // that is past the limit.
    let status = if let Some(error) = dialog.error {
        Line::styled(
            truncate_to_width(error, content_width),
            theme.feedback.error,
        )
    } else if dialog.deriving {
        let label = "Deriving a title…";
        Line::from(shimmered_label_spans(
            label,
            state.shimmer_clock.frame(label, state.spinner_frame),
            theme.text.primary,
            theme.text.subdued,
            truecolor,
        ))
    } else if dialog.saving {
        Line::styled("Saving…", theme.text.subdued)
    } else {
        let style = if dialog.kept_chars > MAX_TITLE_CHARS {
            theme.feedback.error
        } else {
            theme.text.subdued
        };
        Line::styled(format!("{}/{MAX_TITLE_CHARS}", dialog.kept_chars), style)
    };
    lines.push(status);
    const DERIVE_BUTTON: &str = "[ Derive a title ]";
    if derive_line {
        lines.push(Line::styled(DERIVE_BUTTON, theme.accent.primary));
    }
    lines.push(Line::styled(
        if dialog.deriving {
            "Esc stop deriving"
        } else if narrow {
            "Enter save · Esc cancel"
        } else if dialog.offered {
            "Enter save · Ctrl+G derive · Ctrl+U clear · Esc cancel"
        } else {
            "Enter save · Ctrl+U clear · Esc cancel"
        },
        theme.text.subdued,
    ));
    // The button stands second from the bottom of what was written, and is
    // pointable only where the box had the room to draw it.
    let derive_row = area.y + 1 + lines.len() as u16 - 2;
    let derive_drawn = derive_line && derive_row < area.bottom().saturating_sub(1);
    let name = match dialog
        .icon
        .filter(|_| state.settings().appearance.show_icons)
        .and_then(shaman_icons::glyph)
    {
        Some(icon) => format!(" {icon} Rename "),
        None => " Rename ".to_owned(),
    };
    render_overlay_box(
        frame,
        state,
        SelectionSurface::RenameDialog,
        area,
        lines,
        &name,
        theme,
    );
    state.rename_dialog.record_geometry(RenameGeometry {
        dialog: area,
        derive: derive_drawn.then(|| {
            Rect::new(
                area.x + 1,
                derive_row,
                (DERIVE_BUTTON.width() as u16).min(area.width.saturating_sub(2)),
                1,
            )
        }),
    });
}

/// One Workspace Picker Workspace row after its `marker`: the name the
/// Workspace goes by, whether it is where the client is working, whether it
/// cannot be opened now, and the path spelled in full — truncated from the
/// left where the row cannot hold it, so the directories that tell two
/// Workspaces of the same name apart are what survives. A path that says no
/// more than the name, as the Sidekick Workspace's does, is left off.
fn workspace_picker_row_line(
    marker: &str,
    row: &WorkspaceRow,
    width: usize,
    state: &TuiState,
    style: Style,
    theme: &Theme,
) -> Line<'static> {
    let compact = width < usize::from(NARROW_TERMINAL_WIDTH);
    let separator = if compact { " " } else { " · " };
    let show_icons = state.settings().appearance.show_icons;
    // Each mark keeps its place however long the name: the name gives way to
    // them, as the path gives way to the name.
    let current = row.current.then(|| current_workspace_mark(compact));
    let unavailable = row
        .unavailable
        .is_some()
        .then(|| unavailable_workspace_mark(compact));
    let marks_width = current
        .into_iter()
        .chain(unavailable)
        .map(|mark| separator.width() + mark.width())
        .sum::<usize>();
    let name = icon_label(
        show_icons,
        row.icon.unwrap_or(shaman_icons::FOLDER),
        &row.name,
    );
    let name = truncate_to_width(
        &name,
        width
            .saturating_sub(marker.width())
            .saturating_sub(marks_width),
    );
    let mut head = format!("{marker}{name}");
    if let Some(current) = current {
        head.push_str(separator);
        head.push_str(current);
    }
    let mut used = head.width();
    let mut spans = vec![Span::styled(head, style)];
    // The unavailable mark is drawn as a warning over the row's own style,
    // so it still stands out on the row the reader is on.
    if let Some(unavailable) = unavailable {
        used += separator.width() + unavailable.width();
        spans.push(Span::styled(separator.to_owned(), style));
        spans.push(Span::styled(
            unavailable.to_owned(),
            style.patch(theme.feedback.warning),
        ));
    }
    let label = state.workspace_label(state.model.workspace_picker().origin(), &row.path);
    let path_budget = width.saturating_sub(used).saturating_sub(separator.width());
    if path_budget > 0 && label != row.name {
        spans.push(Span::styled(
            format!(
                "{separator}{}",
                truncate_from_left_to_width(&label, path_budget)
            ),
            style,
        ));
    }
    Line::from(spans)
}

/// What marks the Workspace the client is working in wherever Workspaces are
/// listed: in words, or by its letter alone where a row is narrow.
const fn current_workspace_mark(compact: bool) -> &'static str {
    if compact { "C" } else { "[current]" }
}

/// What marks a Workspace its Server cannot read now, so cannot be opened:
/// in words, or by a sign alone where a row is narrow.
const fn unavailable_workspace_mark(compact: bool) -> &'static str {
    if compact { "!" } else { "[unavailable]" }
}

/// The Icon Picker: a Workspace-Picker-style overlay whose rows are a grid of
/// glyph-only cells rather than a column of text, so a reader chooses by
/// shape rather than by name. Cells are recorded at draw time the way the
/// Subagent Picker records its rows, which is what lets a pointer press
/// resolve to a Catalog name later.
fn render_icon_picker(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(48),
        main.height.saturating_sub(2).min(14),
    );
    let content_width = area.width.saturating_sub(2);
    let content_height = usize::from(area.height.saturating_sub(2));
    let content_x = area.x.saturating_add(1);
    let content_y = area.y.saturating_add(1);
    let mut lines = Vec::with_capacity(content_height);
    let shows_search = content_height >= 3;
    let shows_footer = content_height >= 2;
    if shows_search {
        lines.push(Line::styled(
            picker_search_line(state.icon_picker.query(), usize::from(content_width)),
            theme.text.subdued,
        ));
    }
    let footer_rows = usize::from(shows_footer);
    let grid_capacity = content_height.saturating_sub(lines.len() + footer_rows);
    let columns = icon_picker::columns_for_width(content_width);
    let grid_rows = state.icon_picker.visible_rows(columns, grid_capacity);
    if grid_rows.is_empty() {
        if lines.len() < content_height {
            lines.push(Line::styled("No icons found", theme.text.subdued));
        }
    } else {
        for row in &grid_rows {
            let row_y = content_y.saturating_add(lines.len() as u16);
            let mut spans = Vec::with_capacity(row.len().saturating_mul(2));
            let mut column_x = content_x;
            for (index, cell) in row.iter().enumerate() {
                if index > 0 {
                    spans.push(Span::raw(" "));
                    column_x = column_x.saturating_add(icon_picker::CELL_GUTTER);
                }
                let style = if cell.selected {
                    theme.selection.focused
                } else {
                    theme.text.primary
                };
                spans.push(Span::styled(format!(" {} ", cell.entry.glyph), style));
                state.icon_picker.record_cell(
                    row_y,
                    column_x..column_x.saturating_add(icon_picker::CELL_WIDTH),
                    cell.entry.name,
                );
                column_x = column_x.saturating_add(icon_picker::CELL_WIDTH);
            }
            lines.push(Line::from(spans));
        }
    }
    if shows_footer && lines.len() < content_height {
        let footer = state
            .icon_picker
            .focused_entry()
            .map_or("No icons found", |entry| entry.name);
        lines.push(Line::styled(
            truncate_to_width(footer, usize::from(content_width)),
            theme.text.subdued,
        ));
    }
    render_overlay_box(
        frame,
        state,
        SelectionSurface::Icons,
        area,
        lines,
        " Choose icon ",
        theme,
    );
}

/// The height a Model picker stands at once it has the room to detail the
/// focused Model in a pane beside its list rather than a strip beneath it.
const MODEL_PICKER_SPLIT_HEIGHT: u16 = 22;
/// The share of a split picker's width its list keeps, in twentieths.
const MODEL_PICKER_SPLIT_LIST: u16 = 9;
/// The fewest content rows a narrow picker keeps before it spares any for the
/// focused Model's strip.
const MODEL_PICKER_STRIP_MIN_HEIGHT: u16 = 10;

fn render_model_picker(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let split = SplitBox::fits(main).then(|| {
        let area = SplitBox::area(main, MODEL_PICKER_SPLIT_HEIGHT);
        SplitBox::new(area, SplitBox::inner(area), MODEL_PICKER_SPLIT_LIST)
    });
    let area = split.as_ref().map_or_else(
        || {
            centered_rect(
                main,
                main.width.saturating_sub(4).min(76),
                main.height.saturating_sub(2).min(14),
            )
        },
        |split| split.area,
    );
    let list_area = split
        .as_ref()
        .map_or_else(|| SplitBox::inner(area), |split| split.list);
    let content_width = list_area.width;
    let content_height = list_area.height;
    let focused = state.model_picker.list().focused_model();
    // A narrow picker spares its strip wherever a listed Model has details to
    // tell, whichever row focus stands on, so the list holds its height.
    let strip = (split.is_none()
        && content_height >= MODEL_PICKER_STRIP_MIN_HEIGHT
        && state.model_picker.list().lists_details())
    .then(|| model_details::strip_lines(focused, content_width, theme));
    // The strip stands beneath a rule of its own.
    let strip_rows = strip.as_ref().map_or(0, |strip| strip.len() + 1);
    let mut lines = Vec::with_capacity(usize::from(content_height));
    let mut wrapped = Vec::new();
    if content_height >= 3 {
        lines.push(Line::styled(
            picker_search_line(
                state.model_picker.list().query(),
                usize::from(content_width),
            ),
            theme.text.subdued,
        ));
    }
    if state.model_picker.is_loading() && lines.len() < usize::from(content_height) {
        lines.push(Line::styled("Loading models…", theme.text.subdued));
    } else {
        let footer_rows = usize::from(content_height >= 3);
        let room = usize::from(content_height).saturating_sub(lines.len() + strip_rows);
        let drawn = state.model_picker.draw_rows(
            room.saturating_sub(footer_rows),
            room,
            content_width,
            state.agent_selection().as_ref(),
            RowLayout {
                identified_beside: split.is_some(),
            },
            theme,
        );
        let above = lines.len();
        state.model_picker.list().place(
            &drawn.entries,
            Rect {
                y: list_area.y + above as u16,
                height: content_height.saturating_sub(above as u16),
                ..list_area
            },
        );
        lines.extend(drawn.lines);
        wrapped.extend(drawn.wrapped.into_iter().map(|line| WrappedLine {
            row: above + line.row,
            ..line
        }));
        if !state.model_picker.list().has_rows() && lines.len() < usize::from(content_height) {
            lines.push(Line::styled("No models found", theme.text.subdued));
        }
    }
    if let Some(strip) = strip {
        lines.push(Line::styled(
            "─".repeat(usize::from(content_width)),
            theme.border.default,
        ));
        lines.extend(strip);
    }
    if content_height >= 3 && lines.len() < usize::from(content_height) {
        lines.push(Line::styled(
            truncate_to_width(
                "Type to search · Enter select · Esc close",
                usize::from(content_width),
            ),
            theme.text.subdued,
        ));
    }
    clear_over(frame, state, area);
    frame.render_widget(titled_overlay_block(" Models ", theme), area);
    frame.render_widget(Paragraph::new(lines), list_area);
    let Some(split) = split else {
        record_overlay_selection_around(
            frame,
            state,
            area,
            SelectionSurface::Models,
            true,
            &wrapped,
        );
        return;
    };
    let pane_content = split.pane_content();
    let details = focused.map(DetailsPane::new);
    let drawn = details
        .as_ref()
        .map(|details| details.draw(pane_content.width, usize::from(pane_content.height), theme));
    let (pane_lines, pane_wrapped) =
        drawn.map_or_else(Default::default, |drawn| (drawn.lines, drawn.wrapped));
    split.draw_pane(frame, pane_lines, false, theme);
    split.record_selection(
        frame,
        state,
        SelectionSurface::Models,
        SplitWrapped {
            list: &wrapped,
            pane: &pane_wrapped,
        },
        &[],
    );
}

/// The layout a box takes once it is wide enough to detail what focus stands
/// on in a pane beside its list, rather than in a headline or a strip with it:
/// the box itself, its list keeping the left of its body, and the pane on the
/// right behind a rule of its own. The Model picker and the settings panel
/// both split this way, so they split at the same width and stand at the same
/// width once they do.
struct SplitBox {
    area: Rect,
    list: Rect,
    pane: Rect,
}

impl SplitBox {
    /// The room a box needs before it splits, and the width it stands at once
    /// it does.
    const MIN_WIDTH: u16 = 100;
    const WIDTH: u16 = 116;

    /// Whether `main` has the room for a box to split.
    fn fits(main: Rect) -> bool {
        main.width.saturating_sub(4) >= Self::MIN_WIDTH
    }

    /// Where a split box `height` rows tall at most stands, centered in
    /// `main`.
    fn area(main: Rect, height: u16) -> Rect {
        centered_rect(
            main,
            main.width.saturating_sub(4).min(Self::WIDTH),
            main.height.saturating_sub(2).min(height),
        )
    }

    /// The rows and columns inside a box's border.
    fn inner(area: Rect) -> Rect {
        area.inner(ratatui::layout::Margin::new(1, 1))
    }

    /// The box at `area`, its `body` — whatever of the inside of its border
    /// is not spanned by a line of its own — split so the list keeps
    /// `list_twentieths` of the width and the pane the rest, a column apart.
    fn new(area: Rect, body: Rect, list_twentieths: u16) -> Self {
        let [list, pane] = Layout::horizontal([
            Constraint::Length(body.width * list_twentieths / 20),
            Constraint::Fill(1),
        ])
        .spacing(1)
        .areas(body);
        Self { area, list, pane }
    }

    /// The pane's rule in `rule`, and the column of padding standing its text
    /// off it.
    fn pane_block(rule: Style) -> Block<'static> {
        Block::default()
            .borders(Borders::LEFT)
            .border_style(rule)
            .padding(Padding::left(1))
    }

    /// Where the pane's text goes, past its rule and padding.
    fn pane_content(&self) -> Rect {
        Self::pane_block(Style::default()).inner(self.pane)
    }

    /// Draws `lines` in the pane behind its rule, which takes the accent while
    /// the pane `holds_keys`: that is how the pane reads as the side that has
    /// them.
    fn draw_pane(
        &self,
        frame: &mut Frame<'_>,
        lines: Vec<Line<'static>>,
        holds_keys: bool,
        theme: &Theme,
    ) {
        let rule = if holds_keys {
            theme.accent.primary
        } else {
            theme.border.default
        };
        frame.render_widget(
            Paragraph::new(lines).block(Self::pane_block(rule)),
            self.pane,
        );
    }

    /// Records what a selection reads: the list and the pane apart, each with
    /// the lines it wrapped, so a selection in one never takes in the other's
    /// text beside it; and each of `spanning`, a row drawn across the whole
    /// box, whole.
    fn record_selection(
        &self,
        frame: &mut Frame<'_>,
        state: &TuiState,
        surface: SelectionSurface,
        wrapped: SplitWrapped<'_, '_>,
        spanning: &[Rect],
    ) {
        let mut parts = vec![
            (self.list, wrapped.list),
            (self.pane_content(), wrapped.pane),
        ];
        parts.extend(spanning.iter().map(|area| (*area, &[][..])));
        record_overlay_selection_parts(frame, state, self.area, surface, &parts);
    }
}

/// The lines each side of a split box wrapped, which a selection reads as the
/// lines they were written as.
struct SplitWrapped<'s, 'a> {
    list: &'s [WrappedLine<'a>],
    pane: &'s [WrappedLine<'a>],
}

fn render_approval_posture_picker(
    frame: &mut Frame<'_>,
    state: &TuiState,
    main: Rect,
    theme: &Theme,
) {
    let rows = state.approval_posture_picker.rows(&state.posture_bounds());
    let room = main.height.saturating_sub(4);
    let width = main.width.saturating_sub(8).min(76);
    let content_width = usize::from(width.saturating_sub(2));
    // Why a choice may not be taken is said on its row, or, where one is too
    // narrow for it, whole beneath them all: of the choice focus is on, or else
    // of the first there is, which is as a rule why none of them may.
    let named = |row: &PostureRow| {
        let marker = if row.focused { "› " } else { "  " };
        format!("{marker}{}", row.label)
    };
    let fits = |row: &PostureRow| {
        row.why_not_allowed
            .as_ref()
            .is_none_or(|why| named(row).width() + " · ".width() + why.width() <= content_width)
    };
    let on_the_rows = rows.iter().all(fits);
    let text = |row: &PostureRow| match &row.why_not_allowed {
        Some(why) if on_the_rows => format!("{} · {why}", named(row)),
        Some(_) => format!("{} · not allowed", named(row)),
        None => named(row),
    };
    let said = rows
        .iter()
        .filter(|row| !on_the_rows && row.why_not_allowed.is_some())
        .max_by_key(|row| (row.focused, std::cmp::Reverse(row.index)))
        .and_then(|row| row.why_not_allowed.as_ref())
        .map_or_else(Vec::new, |why| {
            wrapped_lines(why, width.saturating_sub(2), theme.feedback.warning)
        });
    let said = if said.len() < usize::from(room) {
        said
    } else {
        Vec::new()
    };
    let height = u16::try_from(rows.len() + said.len())
        .unwrap_or(u16::MAX)
        .min(room)
        .saturating_add(2);
    let area = centered_rect(main, width, height);
    let capacity = usize::from(area.height.saturating_sub(2)).saturating_sub(said.len());
    let selected = rows.iter().position(|row| row.focused);
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    let mut lines = state
        .approval_posture_picker
        .window()
        .show(rows, capacity, selected)
        .enumerate()
        .map(|(offset, row)| {
            state.approval_posture_picker.targets().record_row(
                inner,
                inner.y + offset as u16,
                row.index,
            );
            Line::styled(
                truncate_to_width(&text(&row), content_width),
                if row.focused {
                    theme.text.primary
                } else {
                    theme.text.subdued
                },
            )
        })
        .collect::<Vec<_>>();
    lines.extend(said);
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(" Approval posture ", theme)),
        area,
    );
}

fn render_theme_picker(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let area = centered_rect(
        main,
        main.width.saturating_sub(4).min(64),
        main.height.saturating_sub(2).min(14),
    );
    let content_width = area.width.saturating_sub(2);
    let content_height = area.height.saturating_sub(2);
    let mut lines = Vec::with_capacity(usize::from(content_height));
    if content_height >= 3 {
        lines.push(Line::styled(
            picker_search_line(state.theme_picker.query(), usize::from(content_width)),
            theme.text.subdued,
        ));
    }
    let footer_rows = usize::from(content_height >= 3);
    let row_capacity = usize::from(content_height).saturating_sub(lines.len() + footer_rows);
    let inner = area.inner(ratatui::layout::Margin::new(1, 1));
    for ThemePickerRow {
        index,
        name,
        source,
        selected,
        current,
    } in state.theme_picker.visible_rows(row_capacity)
    {
        let y = inner.y + lines.len() as u16;
        state.theme_picker.targets().record_row(inner, y, index);
        lines.push({
            let marker = if selected { "› " } else { "  " };
            let current = if current { " · [current]" } else { "" };
            let source = if matches!(source, crate::theme::ThemeSource::User) {
                " · [user]"
            } else {
                ""
            };
            let display_name = if name == "system" { "System" } else { name };
            Line::styled(
                truncate_to_width(
                    &format!("{marker}{display_name}{source}{current}"),
                    usize::from(content_width),
                ),
                if selected {
                    theme.selection.focused
                } else {
                    theme.text.primary
                },
            )
        });
    }
    if !state.theme_picker.has_rows() && lines.len() < usize::from(content_height) {
        lines.push(Line::styled("No themes found", theme.text.subdued));
    }
    if content_height >= 3 && lines.len() < usize::from(content_height) {
        lines.push(Line::styled(
            truncate_to_width(
                "Type to search · Enter select · Esc cancel",
                usize::from(content_width),
            ),
            theme.text.subdued,
        ));
    }
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(" Themes ", theme)),
        area,
    );
    record_overlay_selection(frame, state, area, SelectionSurface::Themes, true);
}

/// What the tab bar puts between two labels, which the hit test steps over as
/// the drawing does.
const SETTINGS_TAB_GAP: &str = " ";

/// What a tab bar too narrow for every tab draws in place of those it leaves
/// out at either end.
const SETTINGS_TAB_ELIDED: &str = "…";

/// What stands between two controls the footer teaches.
const SETTINGS_HINT_GAP: &str = " · ";

/// The height a settings panel stands at once it has the room to detail the
/// focused Setting in a pane beside its rows rather than a headline above
/// them: one size whichever tab it shows, so a reader walking the tabs never
/// watches the pane move.
const SETTINGS_PANEL_SPLIT_HEIGHT: u16 = 24;
/// The share of a split panel's width its rows keep, in twentieths.
const SETTINGS_PANEL_SPLIT_LIST: u16 = 10;

/// The settings panel: the tab bar, the rows of the tab being shown, what each
/// is worth right now, and whether that value is the reader's own pin or the
/// built-in default. Rows come straight from the latest effective-settings
/// snapshot, so an edit moves a row only once the server has answered for it.
///
/// A wide panel splits beneath its tab bar: the rows keep the left, and a pane
/// on the right details the focused Setting, whatever asks something of the
/// reader first — or, on the Providers tab, the focused Provider and its own
/// Settings. A narrow one heads its rows with the focused Setting's headline
/// instead, and having no pane to list a Provider's own Settings in, lists
/// them in the Providers' place once the reader steps in onto them.
///
/// Drawing is also what tells the panel where it ended up, because the box's
/// height, the tab labels' columns, and the window of rows that fit are all
/// decided here. A pointer is resolved against that record, so the reader can
/// only ever click something this frame actually drew.
fn render_settings_panel(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    if state
        .model
        .identity_step
        .is_open_for(RequestingOverlay::Settings)
    {
        let area = centered_rect(
            main,
            main.width.saturating_sub(4).min(80),
            main.height.min(22),
        );
        if let Some(lines) = state
            .model
            .identity_step
            .render_lines(area.width.saturating_sub(2), theme)
        {
            return render_overlay_box(
                frame,
                state,
                SelectionSurface::Settings,
                area,
                lines,
                " Remote access ",
                theme,
            );
        }
    }
    if state.settings_panel.shows_integrations() {
        integrations::render_integrations_panel(frame, state, main, theme);
        return;
    }
    let panel = &state.settings_panel;
    let inventory = &state.provider_inventory;
    let rows = panel.rows(state.settings(), state.pinned_settings(), inventory);
    let focus = panel.focus(state.settings(), state.pinned_settings(), inventory);
    let split = SplitBox::fits(main);
    let width = main.width.saturating_sub(4).min(76);
    let provider = focus.as_ref().and_then(|focus| focus.provider.as_ref());
    // A narrow panel with the keys on a Provider's own Settings lists those
    // in the Providers' place, beneath a line naming the Provider they are.
    let drilled = provider.filter(|provider| !split && provider.holds_keys);
    // What fixes the focused Provider, whole, on as many lines as it takes
    // beneath the headline: its row has room for none of it. A split panel's
    // pane carries it instead, and a panel listing the Provider's own
    // Settings is about those.
    // What the last act on a Provider came to, or what confirming one would
    // do, goes there whole too, ahead of any fix, and whether or not the
    // Provider's own Settings are listed, since an act is taken from them.
    let note = focus
        .as_ref()
        .filter(|focus| !split && focus.error.is_none())
        .and_then(|focus| focus.note.as_deref());
    let beneath = focus
        .as_ref()
        .filter(|focus| !split && drilled.is_none() && focus.error.is_none())
        .and_then(|focus| focus.condition.as_ref()?.beneath());
    let fix = note.or(beneath.as_deref());
    let fix = fix.map(|fix| WrappedText::new(fix, "", width.saturating_sub(2)));
    let fix_height = fix.as_ref().map_or(0, WrappedText::height);
    let listed = drilled.map_or(rows.len(), |provider| provider.settings.len() + 1);
    // A tab lists a known number of rows, so a narrow panel is exactly as tall
    // as it needs to be: two borders around the tab bar and the headline,
    // whatever fix goes beneath it, one row per Setting, and the controls.
    let area = if split {
        SplitBox::area(main, SETTINGS_PANEL_SPLIT_HEIGHT)
    } else {
        let wanted =
            u16::try_from(listed.saturating_add(5).saturating_add(fix_height)).unwrap_or(u16::MAX);
        centered_rect(main, width, main.height.saturating_sub(2).min(wanted))
    };
    let inner = SplitBox::inner(area);
    let content_width = usize::from(inner.width);
    let content_height = usize::from(inner.height);
    let content_left = inner.x;
    let content_top = inner.y;
    // Inside the border on both sides, so the box's own frame and the screen it
    // covers are surfaces a click passes through.
    let content_columns = content_left
        ..area
            .x
            .saturating_add(area.width)
            .saturating_sub(1)
            .max(content_left);
    // Every tab where the box is wide enough, so the reader can see what the
    // panel holds without visiting it, and otherwise the run around the active
    // one; the active one is drawn as the accent. A box too short for
    // its own content gives this line up first, because a tab bar over no rows
    // says nothing about the Settings the reader came for.
    let tabs = (content_height >= 4)
        .then(|| settings_tab_bar(state, content_left, content_top, content_width, theme));
    let footer_rows = usize::from(content_height >= 3);
    let footer = if panel.keys() == PanelKeys::RemoteAccess
        && let Some((RequestingOverlay::Settings, notice, _)) = &state.identity_step_notice
    {
        Line::styled(notice.clone(), theme.text.subdued)
    } else {
        Line::styled(
            settings_footer(
                &rows,
                provider,
                panel.lists_providers(),
                (panel.keys() == PanelKeys::RemoteAccess).then_some(state.platform),
                panel.software_update_focused(inventory),
                content_width,
            ),
            theme.text.subdued,
        )
    };
    if split {
        render_split_settings_panel(
            frame,
            state,
            SplitSettingsPanel {
                area,
                content_columns,
                tabs,
                rows,
                focus,
                footer: (footer_rows > 0).then_some(footer),
            },
            theme,
        );
        return;
    }
    let mut lines = Vec::with_capacity(content_height);
    let tab_bar = tabs.map(|(line, bar)| {
        lines.push(line);
        bar
    });
    // The Rows for the headline and the fix beneath it, leaving one for the
    // focused row and the controls theirs. A fix that cannot go whole beneath
    // the headline takes the headline's line too: the reader's row already
    // names the condition, and what fixes it is what they came for.
    let beneath_tabs = content_height.saturating_sub(lines.len() + footer_rows + 1);
    let fix_takes_headline = fix_height > 0 && fix_height >= beneath_tabs;
    if content_height >= 2 && !fix_takes_headline {
        // What the focused Setting does, what its Provider has to say for
        // itself, or why the last edit never reached the Config Document — a
        // failed edit is the most urgent of the three, so it takes the line,
        // and a Provider's own condition outranks the description of a Setting
        // the reader can read off the row anyway. Among a Provider's own
        // Settings, the focused one is what the reader is reading about.
        let (headline, style) = match &focus {
            Some(PanelFocus {
                error: Some(error), ..
            }) => (error.clone().into_owned(), theme.feedback.error),
            Some(PanelFocus {
                condition: Some(condition),
                ..
            }) if drilled.is_none() => (condition.headline.to_owned(), theme.text.subdued),
            Some(focus) => (focus.subject.headline(), theme.text.subdued),
            None => (String::new(), theme.text.subdued),
        };
        lines.push(Line::styled(
            truncate_to_width(&headline, content_width),
            style,
        ));
    }
    // The fix gives way before the focused row does, which is the one thing a
    // reader of it must still be able to see, and gives up its start before
    // its end, where every fix names the page or command it sends the reader
    // to. A selection across its lines copies it as written rather than as
    // wrapped.
    let mut wrapped = Vec::new();
    if let Some(fix) = fix {
        let room = content_height.saturating_sub(lines.len() + footer_rows + 1);
        let fix = fix.last(room);
        wrapped.push(fix.wrapped(lines.len()));
        lines.extend(fix.lines(theme.text.primary));
    }
    let capacity = content_height.saturating_sub(lines.len() + footer_rows);
    // The rows begin under whatever has been drawn above them, and the window
    // decides which of the tab's rows those are — so this frame is the only
    // thing that can say what a pointer over them landed on.
    let top = content_top.saturating_add(u16::try_from(lines.len()).unwrap_or(u16::MAX));
    let show_icons = state.settings().appearance.show_icons;
    let (window, provider_window) = match drilled {
        Some(provider) => {
            let drawn = RowList::new(&provider.settings, true)
                .headed_by(&provider.row)
                .presented(show_icons, state.spinner_frame)
                .draw(
                    Some(panel.provider_window()),
                    content_width,
                    capacity,
                    theme,
                );
            // The line naming the Provider stands for its row among the
            // Providers, so pointing at it goes back to them.
            let back = drawn.head_window(
                top,
                content_columns.clone(),
                rows.iter().position(|row| row.selected).unwrap_or(0),
            );
            let window = drawn.window(top, content_columns.clone());
            lines.extend(drawn.lines);
            (back, window)
        }
        None => {
            let drawn = RowList::new(&rows, true)
                .presented(show_icons, state.spinner_frame)
                .draw(Some(panel.window()), content_width, capacity, theme);
            let window = drawn.window(top, content_columns.clone());
            lines.extend(drawn.lines);
            (window, None)
        }
    };
    if footer_rows > 0 && lines.len() < content_height {
        lines.push(footer);
    }
    panel.record_layout(
        PanelLayout::new(content_columns, tab_bar)
            .with_rows(window)
            .with_provider_settings(provider_window),
    );
    draw_overlay_box(
        frame,
        state,
        area,
        lines,
        &state.settings_panel.title(state.settings()),
        theme,
    );
    record_overlay_selection_around(
        frame,
        state,
        area,
        SelectionSurface::Settings,
        true,
        &wrapped,
    );
}

/// The controls the settings panel teaches at its foot: only the keys that do
/// something wherever the keys stand, in the order they are given up where
/// the box is too narrow for all of them — the way out last, and never.
fn settings_footer(
    rows: &[SettingRow],
    provider: Option<&ProviderFocus>,
    lists_providers: bool,
    remote_access: Option<shaman_client_model::chord::Platform>,
    software_update: bool,
    width: usize,
) -> String {
    // Enter is taught only where it does something, so a reader focused on a
    // row that opens onto nothing is never offered a dead key.
    let opens = |rows: &[SettingRow]| {
        rows.iter()
            .find(|row| row.selected)
            .map_or(RowOpens::Nothing, |row| row.opens)
    };
    let mut hints = Vec::new();
    let way_out = match provider {
        Some(provider) if provider.holds_keys => {
            match opens(&provider.settings) {
                RowOpens::Choice => hints.push(Cow::Borrowed("Enter choose")),
                RowOpens::Act => hints.push(Cow::Borrowed("Enter do")),
                RowOpens::Nothing | RowOpens::ProviderSettings => {
                    hints.extend(["Space change", "Ctrl+D reset"].map(Cow::Borrowed));
                }
            }
            "Esc back"
        }
        Some(provider) => {
            hints.push(Cow::Borrowed(if provider.enabled {
                "Space disable"
            } else {
                "Space enable"
            }));
            if provider.row.opens == RowOpens::ProviderSettings {
                hints.push(Cow::Owned(format!(
                    "Enter {}'s settings",
                    provider.row.label
                )));
            }
            hints.extend(["Left/Right tabs", "Ctrl+D reset"].map(Cow::Borrowed));
            if lists_providers {
                hints.extend(PROVIDERS_KEYS.map(Cow::Borrowed));
            }
            "Esc close"
        }
        None => {
            match opens(rows) {
                RowOpens::Choice => {
                    hints.push(Cow::Borrowed("Enter choose"));
                    hints.extend(
                        ["Left/Right tabs", "Space change", "Ctrl+D reset"].map(Cow::Borrowed),
                    );
                }
                RowOpens::Act => {
                    hints.push(Cow::Borrowed("Enter open"));
                    if software_update {
                        hints.push(Cow::Borrowed("c check"));
                    }
                    hints.push(Cow::Borrowed("Left/Right tabs"));
                }
                RowOpens::Nothing | RowOpens::ProviderSettings => {
                    hints.extend(
                        ["Left/Right tabs", "Space change", "Ctrl+D reset"].map(Cow::Borrowed),
                    );
                }
            }
            if lists_providers {
                hints.extend(PROVIDERS_KEYS.map(Cow::Borrowed));
            }
            "Esc close"
        }
    };
    if let Some(platform) = remote_access {
        hints.insert(0, Cow::Borrowed("p peers and identity"));
        if platform == shaman_client_model::chord::Platform::Windows {
            hints.insert(1, Cow::Borrowed("w WSL"));
        }
    }
    hints.push(Cow::Borrowed(way_out));
    while hints.len() > 1 && hints.join(SETTINGS_HINT_GAP).width() > width {
        hints.remove(hints.len() - 2);
    }
    truncate_to_width(&hints.join(SETTINGS_HINT_GAP), width)
}

/// The keys the Providers tab adds: the first three each a row at its foot
/// too, and re-checking every enabled Provider's Availability.
const PROVIDERS_KEYS: [&str; 4] = ["b browse", "a add", "u updates", "r re-check"];

/// What a wide settings panel lays out beneath and around its split: the box,
/// the columns inside its border, the tab bar heading it, its rows, and the
/// controls at its foot.
struct SplitSettingsPanel<'a> {
    area: Rect,
    content_columns: std::ops::Range<u16>,
    tabs: Option<(Line<'static>, TabBar)>,
    rows: Vec<SettingRow>,
    focus: Option<PanelFocus<'a>>,
    footer: Option<Line<'static>>,
}

/// A wide settings panel: the tab bar and the controls span the box, and
/// between them the rows keep the left while the pane beside them details the
/// focused Setting. The rows begin straight beneath the tab bar, the pane
/// carrying what a narrow panel's headline and fix would have taken from them.
/// On the Providers tab the pane lists the focused Provider's own Settings,
/// and whichever side holds the keys reads as focused: its focused row
/// brightly, the other side's dimly, and the pane's rule in the accent while
/// the keys are on it.
fn render_split_settings_panel(
    frame: &mut Frame<'_>,
    state: &TuiState,
    panel: SplitSettingsPanel<'_>,
    theme: &Theme,
) {
    let SplitSettingsPanel {
        area,
        content_columns,
        tabs,
        rows,
        focus,
        footer,
    } = panel;
    let pane_holds_keys = focus
        .as_ref()
        .and_then(|focus| focus.provider.as_ref())
        .is_some_and(|provider| provider.holds_keys);
    let inner = SplitBox::inner(area);
    let (tab_line, tab_bar) = tabs.unzip();
    let tab_rows = u16::from(tab_line.is_some());
    let footer_rows = u16::from(footer.is_some());
    let body = Rect {
        y: inner.y.saturating_add(tab_rows),
        height: inner.height.saturating_sub(tab_rows + footer_rows),
        ..inner
    };
    let split = SplitBox::new(area, body, SETTINGS_PANEL_SPLIT_LIST);
    let list_area = split.list;
    let drawn = RowList::new(&rows, !pane_holds_keys)
        .presented(state.settings().appearance.show_icons, state.spinner_frame)
        .draw(
            Some(state.settings_panel.window()),
            usize::from(list_area.width),
            usize::from(list_area.height),
            theme,
        );
    // A click beside the rows is on the pane, which has nothing to focus but
    // a Provider's own Settings, so the rows answer only for the columns they
    // were drawn across.
    let window = drawn.window(list_area.y, list_area.left()..list_area.right());
    clear_over(frame, state, area);
    frame.render_widget(
        titled_overlay_block(state.settings_panel.title(state.settings()), theme),
        area,
    );
    if let Some(tab_line) = tab_line {
        frame.render_widget(Paragraph::new(tab_line), Rect { height: 1, ..inner });
    }
    frame.render_widget(Paragraph::new(drawn.lines), list_area);
    let pane_content = split.pane_content();
    // Settings are the reader's own Server's, so its Config Documents are named
    // as that Server spells its paths, wherever the Landing stands.
    let paths = state
        .paths_for(&crate::protocol::Origin::Local)
        .unwrap_or_default();
    let details = focus.map(|focus| {
        setting_details::DetailsPane::of(
            focus,
            state.settings(),
            state.model.remotes().offers_machines(),
            state.settings_diagnostics(),
            &paths,
        )
    });
    let drawn = details
        .as_ref()
        .map(|details| details.draw(pane_content.width, usize::from(pane_content.height), theme));
    let (pane_lines, pane_wrapped, provider_settings) = drawn.map_or_else(
        || (Vec::new(), Vec::new(), None),
        |drawn| {
            (
                drawn.pane.lines,
                drawn.pane.wrapped,
                drawn.provider_settings,
            )
        },
    );
    // The Provider's own Settings are the one thing in the pane a pointer can
    // focus, on the rows the pane drew them on.
    let provider_window = provider_settings.map(|shown| RowWindow {
        top: pane_content
            .y
            .saturating_add(u16::try_from(shown.row).unwrap_or(u16::MAX)),
        first: shown.first,
        count: u16::try_from(shown.count).unwrap_or(u16::MAX),
        columns: pane_content.left()..pane_content.right(),
    });
    state.settings_panel.record_layout(
        PanelLayout::new(content_columns, tab_bar)
            .with_rows(window)
            .with_provider_settings(provider_window),
    );
    split.draw_pane(frame, pane_lines, pane_holds_keys, theme);
    // The controls beneath both sides are read whole.
    let footer_area = footer.map(|footer| {
        let footer_area = Rect {
            y: inner.bottom().saturating_sub(1),
            height: 1,
            ..inner
        };
        frame.render_widget(Paragraph::new(footer), footer_area);
        footer_area
    });
    split.record_selection(
        frame,
        state,
        SelectionSurface::Settings,
        SplitWrapped {
            list: &[],
            pane: &pane_wrapped,
        },
        footer_area.as_slice(),
    );
}

/// The tab bar heading the panel at `top`, its labels from `left` across
/// `room` columns, and where each label was drawn, which is what a pointer
/// over the bar resolves against. A bar with too little room for every tab
/// draws the run [`settings_tab_window`] picks, an ellipsis at each end it
/// leaves tabs out of, unless the active tab alone is too wide for it.
fn settings_tab_bar(
    state: &TuiState,
    left: u16,
    top: u16,
    room: usize,
    theme: &Theme,
) -> (Line<'static>, TabBar) {
    let tabs = state.settings_panel.tabs();
    let widths = tabs.iter().map(|tab| tab.title.width()).collect::<Vec<_>>();
    let active = tabs.iter().position(|tab| tab.active).unwrap_or_default();
    let window = settings_tab_window(&widths, active, room);
    // Ellipses only where they fit beside the run: a bar too narrow for even
    // the active tab with them draws it alone.
    let elide = run_width(&widths, &window) <= room;
    let mut spans = Vec::new();
    let mut labels = Vec::new();
    let mut column = left;
    let push = |spans: &mut Vec<Span<'static>>, span: Span<'static>, column: &mut u16| {
        if !spans.is_empty() {
            spans.push(Span::raw(SETTINGS_TAB_GAP));
            *column =
                column.saturating_add(u16::try_from(SETTINGS_TAB_GAP.width()).unwrap_or(u16::MAX));
        }
        let width = u16::try_from(span.width()).unwrap_or(u16::MAX);
        let drawn = *column..column.saturating_add(width);
        *column = drawn.end;
        spans.push(span);
        drawn
    };
    if elide && window.start > 0 {
        push(
            &mut spans,
            Span::styled(SETTINGS_TAB_ELIDED, theme.text.subdued),
            &mut column,
        );
    }
    for tab in &tabs[window.clone()] {
        let columns = push(
            &mut spans,
            Span::styled(
                tab.title,
                if tab.active {
                    theme.accent.primary.add_modifier(Modifier::BOLD)
                } else {
                    theme.text.subdued
                },
            ),
            &mut column,
        );
        labels.push(TabSpan {
            tab: tab.tab,
            columns,
        });
    }
    if elide && window.end < tabs.len() {
        push(
            &mut spans,
            Span::styled(SETTINGS_TAB_ELIDED, theme.text.subdued),
            &mut column,
        );
    }
    (Line::from(spans), TabBar { row: top, labels })
}

/// Which run of tabs, each as wide as `widths` says, a bar `room` columns wide
/// draws around the `active` one: every tab where they all fit, and otherwise
/// the run that fits the most of them, an ellipsis counted at each end it
/// leaves tabs out of. Of runs fitting as many, it keeps a tab beside the
/// active one on either side where it can, so the reader sees where Left and
/// Right lead, and otherwise starts as early as it can, so the bar moves only
/// once the reader walks it past its end. Where no run fits, it is the active
/// tab alone, which [`settings_tab_bar`] draws without ellipses, cut short.
fn settings_tab_window(widths: &[usize], active: usize, room: usize) -> std::ops::Range<usize> {
    (0..=active)
        .flat_map(|start| (active + 1..=widths.len()).map(move |end| start..end))
        .filter(|run| run_width(widths, run) <= room)
        .max_by_key(|run| {
            let beside = usize::from(run.start < active) + usize::from(active + 1 < run.end);
            (run.len(), beside, std::cmp::Reverse(run.start))
        })
        .unwrap_or(active..active + 1)
}

/// How many columns a bar drawing `run` of the tabs `widths` measures takes:
/// its labels, the gaps between them, and an ellipsis and its gap at each end
/// it leaves tabs out of.
fn run_width(widths: &[usize], run: &std::ops::Range<usize>) -> usize {
    let gap = SETTINGS_TAB_GAP.width();
    let elided_width = SETTINGS_TAB_ELIDED.width() + gap;
    widths[run.clone()].iter().sum::<usize>()
        + gap * run.len().saturating_sub(1)
        + elided_width * (usize::from(run.start > 0) + usize::from(run.end < widths.len()))
}

fn render_onboarding(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let server = OwnServer::of(
        state.settings(),
        &state.model_picker,
        state.provider_inventory.latest(),
        state.wsl_escape_hatch(),
    );
    let width = main.width.saturating_sub(4).min(76);
    // The box keeps one height from step to step, and grows past it only for
    // a step with more to draw — every Provider's fix beneath its row — as
    // far as the screen has room.
    let wanted = state
        .onboarding
        .rows_wanted(usize::from(width.saturating_sub(2)), theme, server)
        .saturating_add(2);
    let area = centered_rect(
        main,
        width,
        u16::try_from(wanted)
            .unwrap_or(u16::MAX)
            .max(16)
            .min(main.height.saturating_sub(2)),
    );
    let drawn = state.onboarding.lines(
        usize::from(area.width.saturating_sub(2)),
        usize::from(area.height.saturating_sub(2)),
        theme,
        server,
    );
    draw_overlay_box(frame, state, area, drawn.lines, " Onboarding ", theme);
    // A fix wrapped beneath a Provider's row copies as it was written.
    record_overlay_selection_around(
        frame,
        state,
        area,
        SelectionSurface::Onboarding,
        true,
        &drawn.wrapped,
    );
}

fn render_model_options(frame: &mut Frame<'_>, state: &TuiState, main: Rect, theme: &Theme) {
    let split = SplitBox::fits(main).then(|| {
        let area = SplitBox::area(main, MODEL_PICKER_SPLIT_HEIGHT);
        SplitBox::new(area, SplitBox::inner(area), MODEL_PICKER_SPLIT_LIST)
    });
    let area = split.as_ref().map_or_else(
        || {
            centered_rect(
                main,
                main.width.saturating_sub(4).min(76),
                main.height.saturating_sub(2).min(14),
            )
        },
        |split| split.area,
    );
    let list_area = split
        .as_ref()
        .map_or_else(|| SplitBox::inner(area), |split| split.list);
    let content_width = usize::from(list_area.width);
    let content_height = usize::from(list_area.height);
    let mut lines = Vec::with_capacity(content_height);
    let option_rows = state.model_options.rows(state.model.model_picker());
    let choice_rows = state.model_options.choice_rows();
    let mut pane = DrawnPane::default();
    if let Some(split) = &split {
        let pane_content = split.pane_content();
        let width = pane_content.width;
        if let Some(row) = choice_rows.iter().find(|row| row.selected) {
            pane.line(
                &row.label,
                width,
                theme.text.primary.add_modifier(Modifier::BOLD),
            );
            if row.current {
                pane.line("Current value", width, theme.text.subdued);
            }
            if !row.available {
                pane.line("Unavailable", width, theme.text.subdued);
            }
            if let Some(description) = &row.description {
                pane.blank();
                pane.wrap(description, "", width, theme.text.primary);
            }
            pane.blank();
        }
        if let Some(descriptor) = state.model_options.selected_descriptor() {
            pane.line(
                &descriptor.label,
                width,
                theme.text.primary.add_modifier(Modifier::BOLD),
            );
            if let Some(row) = option_rows.iter().find(|row| row.selected) {
                pane.wrap(&row.value, "", width, theme.text.subdued);
                if !row.available {
                    pane.line("Unavailable", width, theme.text.subdued);
                }
                if let Some(why) = &row.why_not_allowed {
                    pane.wrap(why, "", width, theme.feedback.warning);
                }
            }
            if let Some(description) = &descriptor.description {
                pane.blank();
                pane.wrap(description, "", width, theme.text.primary);
            }
        } else if state.model_options.is_confirm_selected() {
            pane.line(
                "Confirm",
                width,
                theme.text.primary.add_modifier(Modifier::BOLD),
            );
            pane.blank();
            pane.wrap(
                if state.model_options.is_valid() {
                    "Apply the staged model options."
                } else {
                    "The model or a selected value is unavailable. Choose available values before applying."
                },
                "",
                width,
                theme.text.primary,
            );
        }
        pane.fit(usize::from(pane_content.height), theme);
    }
    let model = state
        .model_options
        .model()
        .expect("an open options screen has a model");
    if content_height >= 3 || (state.model_options.is_choice_picker_open() && content_height >= 2) {
        let unavailable = if model.availability == ModelAvailability::Unavailable {
            " · unavailable"
        } else {
            ""
        };
        lines.push(Line::styled(
            truncate_to_width(
                &format!(
                    "{} · {}{unavailable}",
                    model.display_name,
                    state.model_picker.provider_display_name(&model.provider)
                ),
                content_width,
            ),
            theme.accent.primary.add_modifier(Modifier::BOLD),
        ));
    }

    let title = if state.model_options.is_choice_picker_open() {
        let descriptor = state
            .model_options
            .selected_descriptor()
            .expect("an open choice picker has a descriptor");
        if split.is_none() && content_height >= 3 {
            lines.push(Line::styled(
                truncate_to_width(
                    descriptor
                        .description
                        .as_deref()
                        .unwrap_or("Choose a value"),
                    content_width,
                ),
                theme.text.subdued,
            ));
        }
        let footer_rows = usize::from(content_height >= 3);
        let capacity = content_height.saturating_sub(lines.len() + footer_rows);
        let selected = choice_rows.iter().position(|row| row.selected);
        for (index, row) in state.model_options.choices_window().show(
            choice_rows.iter().enumerate().collect(),
            capacity,
            selected,
        ) {
            state.model_options.targets().record_row(
                list_area,
                list_area.y + lines.len() as u16,
                ModelOptionsTarget::Choice(index),
            );
            lines.push(model_option_choice_line(
                row,
                content_width,
                split.is_none(),
                theme,
            ));
        }
        if footer_rows > 0 && lines.len() < content_height {
            lines.push(Line::styled(
                truncate_to_width("Enter choose · Esc cancel all edits", content_width),
                theme.text.subdued,
            ));
        }
        format!(" {} Choices ", descriptor.label)
    } else {
        let footer_rows = usize::from(content_height >= 4);
        // With only one content row, show whichever action owns the focus.
        let confirm_rows = usize::from(
            content_height > lines.len()
                && (content_height > 1 || state.model_options.is_confirm_selected()),
        );
        let capacity = content_height.saturating_sub(lines.len() + footer_rows + confirm_rows);
        // Confirm stands apart below the options, so while it holds focus the
        // window keeps to the foot of them.
        let selected = option_rows
            .iter()
            .position(|row| row.selected)
            .or_else(|| option_rows.len().checked_sub(1));
        for (index, row) in state.model_options.options_window().show(
            option_rows.iter().enumerate().collect(),
            capacity,
            selected,
        ) {
            state.model_options.targets().record_row(
                list_area,
                list_area.y + lines.len() as u16,
                ModelOptionsTarget::Option(index),
            );
            let marker = if row.selected { "› " } else { "  " };
            let unavailable = match &row.why_not_allowed {
                Some(why) => format!(" · {why}"),
                None if row.available => String::new(),
                None => " [unavailable]".to_owned(),
            };
            let description = row
                .description
                .as_ref()
                .filter(|_| split.is_none())
                .map_or_else(String::new, |description| format!(" · {description}"));
            lines.push(Line::styled(
                truncate_to_width(
                    &format!(
                        "{marker}{} · {}{unavailable}{description}",
                        row.label, row.value
                    ),
                    content_width,
                ),
                if row.selected {
                    theme.selection.focused
                } else if row.available {
                    theme.text.primary
                } else {
                    theme.text.subdued
                },
            ));
        }
        if confirm_rows > 0 {
            while lines.len() < content_height.saturating_sub(footer_rows + confirm_rows) {
                lines.push(Line::default());
            }
            let selected = state.model_options.is_confirm_selected();
            let valid = state.model_options.is_valid();
            let marker = if selected { "› " } else { "  " };
            let label = if valid {
                "Confirm"
            } else {
                "Confirm [unavailable]"
            };
            state.model_options.targets().record_row(
                list_area,
                list_area.y + lines.len() as u16,
                ModelOptionsTarget::Option(option_rows.len()),
            );
            lines.push(Line::styled(
                truncate_to_width(&format!("{marker}{label}"), content_width),
                if selected {
                    theme.selection.focused
                } else if valid {
                    theme.text.primary
                } else {
                    theme.text.subdued
                },
            ));
        }
        if footer_rows > 0 && lines.len() < content_height {
            let controls = if state.model_options.is_valid() {
                if state.model_options.is_confirm_selected() {
                    "Enter confirm · Ctrl+Enter apply · Esc cancel"
                } else {
                    "Enter configure · Ctrl+Enter apply · Esc cancel"
                }
            } else {
                "Enter configure · Apply unavailable · Esc cancel"
            };
            lines.push(Line::styled(
                truncate_to_width(controls, content_width),
                theme.text.subdued,
            ));
        }
        " Model options ".to_owned()
    };
    let Some(split) = split else {
        render_overlay_box(
            frame,
            state,
            SelectionSurface::ModelOptions,
            area,
            lines,
            &title,
            theme,
        );
        return;
    };
    clear_over(frame, state, area);
    frame.render_widget(titled_overlay_block(title.as_str(), theme), area);
    frame.render_widget(Paragraph::new(lines), split.list);
    split.draw_pane(frame, pane.lines, false, theme);
    split.record_selection(
        frame,
        state,
        SelectionSurface::ModelOptions,
        SplitWrapped {
            list: &[],
            pane: &pane.wrapped,
        },
        &[],
    );
}

fn model_option_choice_line(
    row: &ModelOptionChoiceRow,
    width: usize,
    show_description: bool,
    theme: &Theme,
) -> Line<'static> {
    let marker = if row.selected { "› " } else { "  " };
    let current = if row.current { " [current]" } else { "" };
    let unavailable = if row.available { "" } else { " [unavailable]" };
    let description = row
        .description
        .as_ref()
        .filter(|_| show_description)
        .map_or_else(String::new, |description| format!(" · {description}"));
    Line::styled(
        truncate_to_width(
            &format!("{marker}{}{current}{unavailable}{description}", row.label),
            width,
        ),
        if row.selected {
            theme.selection.focused
        } else if row.available {
            theme.text.primary
        } else {
            theme.text.subdued
        },
    )
}

/// The line a picker heads its rows with: what the reader has typed to narrow
/// them, spelled the same way in every picker so one is read as readily as the
/// next.
fn picker_search_line(query: &str, width: usize) -> String {
    truncate_to_width(&format!("Search: {query}"), width)
}

fn record_overlay_selection(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    surface: SelectionSurface,
    bordered: bool,
) {
    record_overlay_selection_around(frame, state, area, surface, bordered, &[]);
}

/// [`record_overlay_selection`] for a box that wrapped lines of its own, each
/// placed by the line of the box's content it begins on: a selection reads
/// each of them as the one line it was written as.
fn record_overlay_selection_around(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    surface: SelectionSurface,
    bordered: bool,
    wrapped: &[WrappedLine<'_>],
) {
    let mut content = if bordered {
        area.inner(ratatui::layout::Margin::new(1, 1))
    } else {
        area
    };
    let mut skipped = 0;
    if surface == SelectionSurface::Settings && content.height >= 4 {
        content.y += 1;
        content.height -= 1;
        skipped = 1;
    }
    let wrapped = wrapped
        .iter()
        .filter_map(|line| {
            Some(WrappedLine {
                row: line.row.checked_sub(skipped)?,
                ..line.clone()
            })
        })
        .collect::<Vec<_>>();
    state.selection_overlay_area.set(Some(area));
    let mut surfaces = state.selection_frames.borrow_mut();
    surfaces.clear();
    surfaces.push(SelectionFrame::painted_around(
        surface,
        frame.buffer_mut(),
        content,
        &wrapped,
    ));
}

/// [`record_overlay_selection_around`] for a box laid out in parts side by
/// side, each its own content area with the lines it wrapped, read apart.
fn record_overlay_selection_parts(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    surface: SelectionSurface,
    parts: &[(Rect, &[WrappedLine<'_>])],
) {
    state.selection_overlay_area.set(Some(area));
    let mut surfaces = state.selection_frames.borrow_mut();
    surfaces.clear();
    for (content, wrapped) in parts {
        surfaces.push(SelectionFrame::painted_around(
            surface,
            frame.buffer_mut(),
            *content,
            wrapped,
        ));
    }
}

/// The frame of a picker, dialog, or menu drawn over the rest of the view, with
/// its title in the colour a Theme keeps for the text on a border.
fn titled_overlay_block<'a>(title: impl Into<Line<'a>>, theme: &Theme) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .title(title)
        .title_style(theme.border.title)
        .border_style(theme.border.default)
        .style(theme.surface.overlay)
}

/// Clears `area` for a picker, dialog, or menu drawn over the frame, and
/// records it as covering whatever strip of thumbnails lies beneath, so that
/// strip is left blank rather than drawn over it (ADR 0038).
fn clear_over(frame: &mut Frame<'_>, state: &TuiState, area: Rect) {
    state.attachment_previews.cover(area);
    frame.render_widget(Clear, area);
}

fn render_overlay_box(
    frame: &mut Frame<'_>,
    state: &TuiState,
    surface: SelectionSurface,
    area: Rect,
    lines: Vec<Line<'static>>,
    title: &str,
    theme: &Theme,
) {
    draw_overlay_box(frame, state, area, lines, title, theme);
    record_overlay_selection(frame, state, area, surface, true);
}

/// The bordered box [`render_overlay_box`] draws, for a surface that records
/// its own selection.
fn draw_overlay_box(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    lines: Vec<Line<'static>>,
    title: &str,
    theme: &Theme,
) {
    clear_over(frame, state, area);
    frame.render_widget(
        Paragraph::new(lines).block(titled_overlay_block(title.to_owned(), theme)),
        area,
    );
}

fn session_picker_row_text(
    row: SessionPickerRow<'_>,
    width: usize,
    now: u64,
    state: &TuiState,
) -> (String, Option<(usize, usize)>) {
    let marker = if row.selected { "› " } else { "  " };
    if row.confirming_delete {
        return (
            truncate_to_width(&format!("{marker}Press Ctrl+D again to confirm"), width),
            None,
        );
    }
    let compact = width < usize::from(NARROW_TERMINAL_WIDTH);
    let status = if row.unreadable {
        Some(if compact {
            "U".to_owned()
        } else {
            "[unreadable]".to_owned()
        })
    } else {
        match (compact, row.current, row.active) {
            (_, false, false) => None,
            (true, true, true) => Some("CA".to_owned()),
            (true, true, false) => Some("C".to_owned()),
            (true, false, true) => Some("A".to_owned()),
            (false, true, true) => Some("[current, active]".to_owned()),
            (false, true, false) => Some("[current]".to_owned()),
            (false, false, true) => Some("[active]".to_owned()),
        }
    };
    let age = if compact {
        sidebar_words::compact_age(row.updated_at, now).to_string()
    } else {
        relative_update_time(row.updated_at, now)
    };
    let separator = if compact { " " } else { " · " };
    let remote_tag = row.remote.map(|remote| format!("[{remote}]"));
    let mut metadata = remote_tag
        .iter()
        .cloned()
        .chain(status)
        .chain([age])
        .collect::<Vec<_>>();
    // The Icon's own columns, and the space parting it from the Title, come
    // out of what the Title has to spend. A Session with no Icon — or an
    // unresolved one, or a reader who has Icons hidden — holds no cell open
    // in front of its Title and spends the lot.
    let icon = row
        .icon
        .filter(|_| state.settings().appearance.show_icons)
        .and_then(shaman_icons::glyph)
        .map(|icon| format!("{icon} "))
        .unwrap_or_default();
    let marker_width = marker.width();
    let available = width
        .saturating_sub(marker_width)
        .saturating_sub(icon.width());
    if row.pending_questionnaires > 0 {
        metadata.push(format!("{} pending questions", row.pending_questionnaires));
    }
    if row.pending_approvals > 0 {
        metadata.push(format!("{} pending approvals", row.pending_approvals));
    }
    let fixed_metadata_width = metadata.join(separator).width();
    if let Some(workspace) = row.workspace {
        let minimum_title_width = usize::from(available > 0);
        let path_budget = available
            .saturating_sub(minimum_title_width)
            .saturating_sub(separator.width())
            .saturating_sub(fixed_metadata_width)
            .saturating_sub(separator.width());
        if path_budget > 0 {
            metadata.push(truncate_from_left_to_width(
                &state.workspace_label(row.origin, workspace),
                path_budget,
            ));
        }
    }
    let metadata = metadata.join(separator);
    let title_width = available
        .saturating_sub(metadata.width())
        .saturating_sub(separator.width());
    let title = truncate_to_width(row.title, title_width);
    let tag_start = remote_tag
        .as_ref()
        .map(|_| marker.len() + icon.len() + title.len() + separator.len());
    let content = truncate_to_width(
        &format!("{marker}{icon}{title}{separator}{metadata}"),
        width,
    );
    let tag_range = tag_start.and_then(|start| {
        let end = start + remote_tag.as_ref()?.len();
        (content.get(start..end) == remote_tag.as_deref()).then_some((start, end))
    });
    (content, tag_range)
}

fn session_picker_row_line(
    row: SessionPickerRow<'_>,
    width: usize,
    now: u64,
    theme: &Theme,
    state: &TuiState,
) -> Line<'static> {
    let (content, remote_tag) = session_picker_row_text(row, width, now, state);
    let row_style = if row.selected {
        theme.selection.focused
    } else if row.unreadable {
        theme.text.subdued
    } else {
        theme.text.primary
    };
    let Some((start, end)) = remote_tag else {
        return Line::styled(content, row_style);
    };
    let tag_style = row_style.patch(theme.text.subdued);
    Line::from(vec![
        Span::styled(content[..start].to_owned(), row_style),
        Span::styled(content[start..end].to_owned(), tag_style),
        Span::styled(content[end..].to_owned(), row_style),
    ])
}

fn relative_update_time(updated_at: SessionTimestamp, now: u64) -> String {
    let elapsed_seconds = now.saturating_sub(updated_at.0) / 1_000;
    match elapsed_seconds {
        0..=59 => "now".to_owned(),
        60..=3_599 => format!("{}m ago", elapsed_seconds / 60),
        3_600..=86_399 => format!("{}h ago", elapsed_seconds / 3_600),
        _ => format!("{}d ago", elapsed_seconds / 86_400),
    }
}

#[derive(Clone, Copy, Debug)]
struct RenderedComposer {
    area: Rect,
    /// Where the composer's caret sits, and `None` where no composer was
    /// drawn — a Subagent's Session offers nowhere to type, so no caret may
    /// invite it.
    cursor: Option<Position>,
    /// The Rows directly above it that say what its Remote keeps this side
    /// from, which whatever else is said there stands above.
    banner: u16,
}

/// Where a surface docks over the composer: bordered while the rows above the
/// composer can spare a box, borderless when they are scarce, and centered on
/// the composer's own columns. The completion list and the Subagent Picker
/// dock through the one account, so the two surfaces cannot drift apart.
#[derive(Clone, Copy, Debug)]
struct ComposerDock {
    area: Rect,
    bordered: bool,
}

impl ComposerDock {
    /// The widest a dock stands, and the widest it stands once it details
    /// the selected row in a pane beside its list. Neither stands wider than
    /// the composer it docks over.
    const WIDTH: u16 = 72;
    const SPLIT_WIDTH: u16 = 104;

    /// Docks `desired_rows` of content over the composer, giving up rows from
    /// the bottom when the frame cannot spare them all.
    fn over(frame: &Frame<'_>, composer_area: Rect, desired_rows: u16) -> Self {
        Self::spanning(frame, composer_area, Self::WIDTH, desired_rows)
    }

    /// [`Self::over`], at most `max_width` columns wide and never wider than
    /// the composer, centered on the composer's columns.
    fn spanning(frame: &Frame<'_>, composer_area: Rect, max_width: u16, desired_rows: u16) -> Self {
        let width = composer_area.width.clamp(1, max_width.max(1));
        let room_above = composer_area.y.saturating_sub(frame.area().y);
        let bordered = room_above >= 3;
        let height = if bordered {
            desired_rows.saturating_add(2).min(room_above)
        } else {
            desired_rows.min(room_above.max(1))
        };
        let x = composer_area
            .x
            .saturating_add(composer_area.width.saturating_sub(width) / 2);
        let y = composer_area.y.saturating_sub(height).max(frame.area().y);
        Self {
            area: Rect::new(x, y, width, height),
            bordered,
        }
    }
}

/// The share of a split completion dock's width its list keeps, in
/// twentieths.
const COMPLETION_SPLIT_LIST: u16 = 9;
/// The most rows a split completion dock grows to for its pane: a long
/// description is cut short with an ellipsis rather than standing the dock
/// up over the whole view.
const COMPLETION_SPLIT_PANE_ROWS: usize = 12;

fn render_composer_completion(
    frame: &mut Frame<'_>,
    state: &TuiState,
    composer_area: Rect,
    theme: &Theme,
) {
    // Once the composer is as wide as a dock stands, the dock spans it to
    // detail the selected row beside the list, so a description is read
    // whole rather than cut off at the end of its row.
    if composer_area.width >= ComposerDock::WIDTH
        && render_split_composer_completion(frame, state, composer_area, theme)
    {
        return;
    }
    let completion = &state.composer_completion;
    let listed_rows = completion.rows().len();
    let message = completion.message();
    let desired_rows = listed_rows.min(COMPLETION_ROWS) + usize::from(message.is_some());
    let ComposerDock { area, bordered } =
        ComposerDock::over(frame, composer_area, desired_rows as u16);
    let content_height = usize::from(area.height.saturating_sub(if bordered { 2 } else { 0 }));
    // What the catalog has to say stands beneath the list however far that
    // scrolls, giving way only where there is room for one row of the list.
    let message = message.filter(|_| listed_rows == 0 || content_height > 1);
    let row_capacity = content_height - usize::from(message.is_some()).min(content_height);
    let content_width = area.width.saturating_sub(if bordered { 2 } else { 0 });
    let inner = if bordered {
        area.inner(ratatui::layout::Margin::new(1, 1))
    } else {
        area
    };
    let mut rows = completion
        .visible_rows(row_capacity)
        .into_iter()
        .enumerate()
        .map(|(offset, shown)| {
            if let Some(candidate) = shown.candidate {
                completion
                    .targets()
                    .record_row(inner, inner.y + offset as u16, candidate);
            }
            completion_row_line(
                shown.row,
                shown.selected,
                usize::from(content_width),
                true,
                state,
                theme,
            )
        })
        .collect::<Vec<_>>();
    rows.extend(message.map(|message| {
        completion_row_line(
            CompletionRow::Message(message),
            false,
            usize::from(content_width),
            true,
            state,
            theme,
        )
    }));
    let paragraph = if bordered {
        Paragraph::new(rows).block(titled_overlay_block(completion.title(row_capacity), theme))
    } else {
        Paragraph::new(rows).style(theme.surface.overlay)
    };
    clear_over(frame, state, area);
    completion.record_area(area);
    frame.render_widget(paragraph, area);
    record_overlay_selection(frame, state, area, SelectionSurface::Completions, bordered);
}

/// Draws the completion list docked over the composer with the selected
/// slash command or Skill detailed in a pane beside it, and what the catalog
/// has to say across the foot of the box, answering whether it did: a list
/// with nothing selected to detail, or without the rows above the composer to
/// show the start of every row's description, is drawn as one-line rows
/// instead.
fn render_split_composer_completion(
    frame: &mut Frame<'_>,
    state: &TuiState,
    composer_area: Rect,
    theme: &Theme,
) -> bool {
    let completion = &state.composer_completion;
    let split = |area| {
        let body = SplitBox::inner(area);
        // What the catalog has to say takes the box's last row whole.
        let message_rows = u16::from(completion.message().is_some()).min(body.height);
        let body = Rect {
            height: body.height - message_rows,
            ..body
        };
        let message = Rect {
            y: body.bottom(),
            height: message_rows,
            ..body
        };
        (SplitBox::new(area, body, COMPLETION_SPLIT_LIST), message)
    };
    let width = composer_area.width.min(ComposerDock::SPLIT_WIDTH);
    // The pane is as wide whatever the dock's height, so its width is
    // measured on a box of the dock's width before the dock is stood up.
    let pane_width = split(Rect::new(0, 0, width, 3)).0.pane_content().width;
    let rows = completion.rows();
    let descriptions = rows
        .iter()
        .map(|(_, row)| row_description(state, *row))
        .collect::<Vec<_>>();
    let Some(selected) = rows
        .iter()
        .zip(&descriptions)
        .find_map(|((selected, row), description)| selected.then_some((*row, description)))
        .and_then(|(row, description)| CompletionDetails::of(row, pane_width, description, theme))
    else {
        return false;
    };
    // Sizing the dock to every row's pane, not only the selected one's,
    // holds it still as the selection moves.
    let details = rows
        .iter()
        .zip(&descriptions)
        .filter_map(|((_, row), description)| {
            CompletionDetails::of(*row, pane_width, description, theme)
        })
        .collect::<Vec<_>>();
    let pane_rows = details
        .iter()
        .map(|details| details.pane.lines.len())
        .max()
        .unwrap_or_default()
        .min(COMPLETION_SPLIT_PANE_ROWS);
    let least_rows = details
        .iter()
        .map(CompletionDetails::least_rows)
        .max()
        .unwrap_or_default();
    let message_rows = usize::from(completion.message().is_some());
    let desired_rows = (rows.len().min(COMPLETION_ROWS).max(pane_rows) + message_rows) as u16;
    let ComposerDock { area, bordered } =
        ComposerDock::spanning(frame, composer_area, width, desired_rows);
    let (split, message_area) = split(area);
    if !bordered || usize::from(split.pane_content().height) < least_rows {
        return false;
    }
    let list_width = usize::from(split.list.width);
    let lines = completion
        .visible_rows(usize::from(split.list.height))
        .into_iter()
        .enumerate()
        .map(|(offset, shown)| {
            if let Some(candidate) = shown.candidate {
                completion.targets().record_row(
                    split.list,
                    split.list.y + offset as u16,
                    candidate,
                );
            }
            completion_row_line(shown.row, shown.selected, list_width, false, state, theme)
        })
        .collect::<Vec<_>>();
    let mut pane = selected.pane;
    pane.fit(usize::from(split.pane_content().height), theme);
    clear_over(frame, state, area);
    completion.record_area(area);
    let title = completion.title(usize::from(split.list.height));
    frame.render_widget(titled_overlay_block(title, theme), area);
    frame.render_widget(Paragraph::new(lines), split.list);
    split.draw_pane(frame, pane.lines, false, theme);
    if let Some(message) = completion.message() {
        frame.render_widget(
            Paragraph::new(completion_row_line(
                CompletionRow::Message(message),
                false,
                usize::from(message_area.width),
                false,
                state,
                theme,
            )),
            message_area,
        );
    }
    split.record_selection(
        frame,
        state,
        SelectionSurface::Completions,
        SplitWrapped {
            list: &[],
            pane: &pane.wrapped,
        },
        &[message_area],
    );
    true
}

/// What a completion row's slash command says of itself as things stand,
/// in the model's words; nothing for any other row.
fn row_description(state: &TuiState, row: CompletionRow<'_>) -> Cow<'static, str> {
    match row {
        CompletionRow::Command(command) => state.model.command_description(command.id),
        _ => Cow::Borrowed(""),
    }
}

/// A completion row on one line `width` columns wide, cut short where it is
/// wider. A row that is `described` carries its description and scope beside
/// its name; one whose details stand in a pane beside the list leaves them to
/// the pane.
fn completion_row_line(
    row: CompletionRow<'_>,
    selected: bool,
    width: usize,
    described: bool,
    state: &TuiState,
    theme: &Theme,
) -> Line<'static> {
    let describe = |description: &str, scope: Option<&str>| {
        if !described {
            return String::new();
        }
        let scope = scope.map_or(String::new(), |scope| format!(" · {scope}"));
        format!("  {description}{scope}")
    };
    let content = match row {
        CompletionRow::Command(command) => {
            let slash = command
                .slash
                .expect("Command completion only contains slash-enabled commands");
            let description = if described {
                format!(" · {}", row_description(state, row))
            } else {
                String::new()
            };
            format!("/{}  {}{description}", slash.name, command.title)
        }
        CompletionRow::Model(item) => {
            let label = format!("{}  {}", item.title(), item.machine_names());
            match item.provider_glyph {
                Some(icon) => icon_label(state.settings().appearance.show_icons, icon, &label),
                None => label,
            }
        }
        CompletionRow::Insertion(canonical) => canonical.to_owned(),
        CompletionRow::Reference(target) => super::text_binding::reference_description(target),
        CompletionRow::Skill(skill) => format!(
            "${}{}",
            skill.name,
            describe(&skill.description, skill.scope.as_deref())
        ),
        CompletionRow::StaleSkill(skill) => format!(
            "${}{} · stale",
            skill.name,
            describe(&skill.description, skill.scope.as_deref())
        ),
        CompletionRow::DisabledSkill(skill) => format!(
            "${}{} · limit reached",
            skill.name,
            describe(&skill.description, None)
        ),
        CompletionRow::Message(message) => message.to_owned(),
    };
    Line::styled(
        truncate_to_width(&content, width),
        if matches!(row, CompletionRow::DisabledSkill(_)) {
            theme.action.disabled
        } else if selected {
            theme.selection.focused
        } else {
            theme.text.primary
        },
    )
}

/// Draws the Subagent Picker docked over the composer, as the completion list
/// docks: bordered while the rows above the composer allow it, borderless when
/// they are scarce. The working Subagents stand as the tree they spawned in,
/// the Spinner ticking on every entry, and each row's place is recorded as it
/// lands so the pointer answers exactly what is on screen.
fn render_subagent_picker(
    frame: &mut Frame<'_>,
    state: &TuiState,
    composer_area: Rect,
    theme: &Theme,
) {
    let entries = subagent_picker_entries(state);
    if entries.is_empty() {
        return;
    }
    let selected = state.subagent_picker.selected();
    // One footer line naming the keys, kept only while every entry fits
    // beside it: the rows are what the picker is for.
    let desired_rows = (entries.len() as u16).saturating_add(1);
    let ComposerDock { area, bordered } = ComposerDock::over(frame, composer_area, desired_rows);
    let content_height = usize::from(area.height.saturating_sub(if bordered { 2 } else { 0 }));
    let shows_footer = content_height > entries.len();
    let row_capacity = content_height
        .saturating_sub(usize::from(shows_footer))
        .max(1);
    let content_width = area.width.saturating_sub(if bordered { 2 } else { 0 });
    let content_x = area.x.saturating_add(u16::from(bordered));
    let content_y = area.y.saturating_add(u16::from(bordered));
    // The window follows the entry the reader is on when the tree outgrows
    // the rows above the composer.
    let selected_index = entries
        .iter()
        .position(|entry| Some(&entry.session) == selected);
    let shown =
        state
            .subagent_picker
            .window()
            .settle_rows(entries.len(), row_capacity, selected_index);
    let mut lines = Vec::with_capacity(content_height);
    for entry in entries.iter().skip(shown.start).take(shown.len()) {
        let content = truncate_to_width(
            &format!(
                "{}{} {}",
                entry.guides,
                spinner::frame(state.spinner_frame / 3),
                entry.text
            ),
            usize::from(content_width),
        );
        // A row choosing opens nothing answers no press, and is drawn
        // subdued.
        if entry.opens {
            state.subagent_picker.record_row(
                content_y.saturating_add(lines.len() as u16),
                content_x..content_x.saturating_add(content_width),
                entry.session.clone(),
            );
        }
        lines.push(Line::styled(
            content,
            if !entry.opens {
                theme.text.subdued
            } else if Some(&entry.session) == selected {
                theme.selection.focused
            } else {
                theme.text.primary
            },
        ));
    }
    if shows_footer {
        // The stop key stands in the footer only while the entry the reader
        // is on may be stopped, so the picker never names a key that would
        // do nothing.
        let footer = if selected.is_some_and(|selected| state.subagent_stop_offered(selected)) {
            "Enter open · x stop · Esc close"
        } else {
            "Enter open · Esc close"
        };
        lines.push(Line::styled(
            truncate_to_width(footer, usize::from(content_width)),
            theme.text.subdued,
        ));
    }
    let paragraph = if bordered {
        Paragraph::new(lines).block(titled_overlay_block(" Subagents ", theme))
    } else {
        Paragraph::new(lines).style(theme.surface.overlay)
    };
    clear_over(frame, state, area);
    frame.render_widget(paragraph, area);
    record_overlay_selection(frame, state, area, SelectionSurface::Subagents, bordered);
}

/// One entry the Subagent Picker offers: the Session it opens, the guides
/// that hang it in the tree it spawned in, what its row says after the
/// Spinner, and whether choosing it opens anything.
struct SubagentPickerEntry {
    session: crate::protocol::SessionReference,
    guides: String,
    text: String,
    opens: bool,
}

/// The entries the Subagent Picker offers over the open Session, as the
/// shared model lists them: each working Subagent by its name, the Model its
/// Provider confirmed — named as its own Server's catalog names it — where
/// it lives on another Server or works in another Workspace than its
/// spawner, that place, and its open Interventions, before what it was
/// asked. One on a Server this Client holds no Pairing with says so in the
/// place's stead.
fn subagent_picker_entries(state: &TuiState) -> Vec<SubagentPickerEntry> {
    let places = state.places();
    let catalog = state.model_picker.catalog_names();
    state
        .model
        .subagent_picker_rows()
        .into_iter()
        .map(|row| {
            let opens = row.opens();
            let guides = row.guides();
            let SubagentPickerRowKind::Subagent {
                name,
                title,
                model,
                provider,
                waiting,
                location,
                reach,
                ..
            } = row.kind;
            let model = model
                .map(|model| {
                    let named = catalog
                        .model(&row.session.origin, provider.as_ref(), &model)
                        .unwrap_or_else(|| model_named(&model));
                    format!(" · {named}")
                })
                .unwrap_or_default();
            // One this Client cannot reach keeps its place, and says why it
            // cannot after it.
            let place = location
                .map(|location| {
                    format!(
                        " · {}",
                        entry_place(places.paths, &location, &reach).joined(Separator::Middot)
                    )
                })
                .unwrap_or_default();
            let not_paired = reach
                .not_paired()
                .map(|not_paired| format!(" · {not_paired}"))
                .unwrap_or_default();
            let interventions = waiting
                .filter(|waiting| !waiting.is_empty() && !state.interventions_are_held())
                .map(|waiting| format!(" · {}", waiting.words()))
                .unwrap_or_default();
            SubagentPickerEntry {
                session: row.session,
                guides,
                text: format!("{name}{model}{place}{not_paired}{interventions}: {title}"),
                opens,
            }
        })
        .collect()
}

/// The block a side column is drawn in: the elevated surface, with its rule
/// down the side facing the main view. Holding the edge is pointer feedback
/// of its own; at rest the rule says whether the column owns the keys.
pub(super) fn side_column_block(
    column: &SideColumn,
    owns_input: bool,
    theme: &Theme,
) -> Block<'static> {
    Block::default()
        .style(theme.surface.elevated)
        .borders(column.side().rule())
        .border_style(if column.edge_is_held() {
            theme.accent.primary
        } else if owns_input {
            theme.border.default
        } else {
            theme.border.subdued
        })
}

/// Draws the Sidebar in the column the frame's layout gave it.
fn render_sidebar(
    frame: &mut Frame<'_>,
    state: &TuiState,
    column: Rect,
    theme: &Theme,
    truecolor: bool,
) {
    let block = side_column_block(state.sidebar.column(), state.sidebar_owns_input(), theme);
    let inside = block.inner(column);
    let content = horizontally_inset(inside, 1);
    frame.render_widget(block, column);
    // What a one-line row has no room for of the open Session's pull request
    // stands at the column's foot, and the list above it.
    let card = pull_requests::card_height(state, content.height);
    let content = Rect {
        height: content.height - card,
        ..content
    };
    if card > 0 {
        let area = Rect::new(content.x, content.bottom(), content.width, card);
        pull_requests::render_card(frame, state, area, theme);
    }
    let (lines, rows, rails) = sidebar_lines(state, content, theme);
    frame.render_widget(Paragraph::new(lines).style(theme.surface.elevated), content);
    paint_standing_rails(frame, &rails, inside.x, theme, state, truecolor);
    state
        .selection_frames
        .borrow_mut()
        .push(SelectionFrame::painted(
            SelectionSurface::Sidebar,
            frame.buffer_mut(),
            content,
        ));
    // The columns inside the rule rather than the content's own, so the
    // padding a row is inset by presses the row it insets. The spans the body
    // narrows to a run of one line are measured from the same edges, in
    // `sidebar_lines`.
    state
        .sidebar
        .record_geometry(inside.x..inside.right(), rows);
}

/// Paints each active row's Standing Rail over the column of padding at its
/// left. The glyph and feedback foreground sit over the row's existing
/// background, so focused rows keep their block while still saying what their
/// work is doing. Where the feedback colour is the focus block's own, the
/// glyph takes the block's text foreground instead, so the Rail is never
/// painted invisibly. Settled rows contribute no span here.
///
fn paint_standing_rails(
    frame: &mut Frame<'_>,
    rails: &[StandingRail],
    column: u16,
    theme: &Theme,
    state: &TuiState,
    truecolor: bool,
) {
    let mut origins = state.rail_origins.borrow_mut();
    origins.retain(|reference, _| {
        rails.iter().any(|rail| {
            rail.running
                .as_ref()
                .is_some_and(|(running, _)| running == reference)
        })
    });
    let buffer = frame.buffer_mut();
    for rail in rails {
        let feedback = feedback_style(standing_presentation(rail.standing).feedback, theme);
        let style = if rail.focused && feedback.fg == theme.selection.focused.bg {
            Style::default().fg(theme.selection.focused.fg.unwrap_or(Color::Reset))
        } else {
            feedback
        };
        let animation_frame = rail.running.as_ref().map(|(reference, since)| {
            let (previous_since, origin) = origins
                .entry(reference.clone())
                .or_insert((*since, state.spinner_frame));
            if previous_since != since {
                *previous_since = *since;
                *origin = state.spinner_frame;
            }
            state.spinner_frame.wrapping_sub(*origin)
        });
        for row in rail.rows.clone() {
            if let Some(cell) = buffer.cell_mut(Position::new(column, row)) {
                if rail.focused {
                    cell.set_style(theme.selection.focused);
                }
                cell.set_symbol("▎");
                cell.set_style(style);
                if let Some(animation_frame) = animation_frame {
                    cell.set_style(shimmer::fade_style(
                        cell.style(),
                        animation_frame,
                        truecolor,
                    ));
                }
            }
        }
    }
}

struct StandingRail {
    /// Where the Rail shimmers: the row of a Working or a Monitoring Session,
    /// alike, keyed by when that began so the shimmer restarts with it.
    running: Option<(crate::protocol::SessionReference, SessionTimestamp)>,
    rows: std::ops::Range<u16>,
    standing: SessionStanding,
    focused: bool,
}

/// The style a Standing's role is drawn in, from the TUI's theme: the model
/// maps a Standing to its role ([`StatusRole::of_standing`]).
const fn feedback_style(role: StatusRole, theme: &Theme) -> Style {
    match role {
        StatusRole::Warning => theme.feedback.warning,
        StatusRole::Info => theme.feedback.info,
        StatusRole::Error => theme.feedback.error,
        StatusRole::Success => theme.feedback.success,
    }
}

/// How long work has been running, as the model says it.
pub(super) use sidebar_words::working_duration;

/// Draws the context menu a reader opened on a Sidebar row, anchored at the
/// cell they pointed at and pulled back inside the frame where the box would
/// otherwise run off it. Drawn after the main view, because a menu stands over
/// whatever it was opened in front of.
fn render_sidebar_menu(frame: &mut Frame<'_>, state: &TuiState, theme: &Theme) {
    let Some(mut menu) = state.sidebar.menu() else {
        return;
    };
    // Preserve "Try again now" unless the banner offers a local remedy.
    if let Some(origin) = &menu.unreachable
        && let action @ (shaman_client_model::relays::RecoveryAction::PairAgain
        | shaman_client_model::relays::RecoveryAction::Details { .. }
        | shaman_client_model::relays::RecoveryAction::Relay { .. }) =
            state.recovery_action(origin)
    {
        let offer = action.label();
        for entry in &mut menu.items {
            if entry.item == SidebarMenuItem::TryAgain {
                entry.label = offer;
            }
        }
    }
    let items = menu
        .items
        .iter()
        .map(|item| {
            (
                item.label,
                menu_item_style(theme, item.selected, item.destructive),
            )
        })
        .collect::<Vec<_>>();
    if let Some(drawn) = render_context_menu(
        frame,
        state,
        theme,
        menu.anchor,
        &items,
        SelectionSurface::SidebarMenu,
    ) {
        state.sidebar.record_menu_geometry(SidebarMenuGeometry {
            columns: drawn.columns,
            top: drawn.top,
            count: drawn.count,
        });
    }
}

/// The Sidebar's whole body: the search box, then what the server last
/// refused, then the Workspace selector, then the active Sessions, then the
/// shelf heading and its visible settled rows, or
/// the one line that stands in for a list there is nothing to draw.
///
/// Reports the geometry the body came out at alongside the lines themselves,
/// because only the pass that lays the rows out knows which screen rows each
/// one took: rows are not all the same height, and the window decides how many
/// of them there are.
fn sidebar_lines(
    state: &TuiState,
    content: Rect,
    theme: &Theme,
) -> (Vec<Line<'static>>, Vec<SidebarSpan>, Vec<StandingRail>) {
    let width = usize::from(content.width);
    let driving = state.sidebar_owns_input();
    let mut lines = vec![sidebar_search_line(state.sidebar.query(), width, theme)];
    let error = state.model.sidebar().error();
    if let Some(error) = error {
        lines.push(Line::styled(
            truncate_to_width(error, width),
            theme.feedback.error,
        ));
    }
    // The selector stands between the search box and the list it governs, and
    // is a row the reader can press, so it is the first span this frame
    // records — along with the affordance sharing its line, which answers the
    // columns at the right of it.
    let selector_row = content
        .y
        .saturating_add(u16::try_from(lines.len()).unwrap_or_default());
    lines.push(sidebar_selector_line(
        &state
            .sidebar
            .selector(state.model.sidebar(), &|origin, path| {
                state.workspace_name(origin, path)
            }),
        width,
        driving,
        theme,
    ));
    let selector_rows = selector_row..selector_row.saturating_add(1);
    // Where the label gives way to the affordance, and the Sidebar's own edges
    // either side of the pair: the padding a row is inset by presses the row it
    // insets, so the spans run out to the rule rather than to the content.
    let split = content
        .right()
        .saturating_sub(u16::try_from(NEW_SESSION.width()).unwrap_or_default());
    let mut rows = vec![
        SidebarSpan {
            rows: content.y..content.y.saturating_add(1),
            columns: None,
            target: SidebarTarget::Search,
        },
        SidebarSpan {
            rows: selector_rows.clone(),
            columns: Some(content.x.saturating_sub(1)..split),
            target: SidebarTarget::Selector,
        },
        SidebarSpan {
            rows: selector_rows,
            columns: Some(split..content.right().saturating_add(1)),
            target: SidebarTarget::NewSession,
        },
    ];
    let capacity = usize::from(content.height).saturating_sub(lines.len());
    let entries = state.sidebar.visible_entries(
        state.model.sidebar(),
        capacity,
        state.sidebar_highlight().as_ref(),
        &|origin, path| state.workspace_name(origin, path),
    );
    if entries.is_empty() {
        lines.extend(
            state
                .model
                .sidebar()
                .empty_reading(!state.sidebar.query().is_empty())
                .map(|reading| Line::styled(reading, theme.text.subdued)),
        );
        return (lines, rows, Vec::new());
    }
    let now = SessionTimestamp::now().0;
    let mut top = content
        .y
        .saturating_add(u16::try_from(lines.len()).unwrap_or_default());
    let mut rails = Vec::new();
    let mut room = capacity;
    let spare = capacity.saturating_sub(entries.iter().map(SidebarEntry::lines).sum());
    for entry in entries {
        if matches!(entry, SidebarEntry::Heading { .. }) {
            lines.extend(std::iter::repeat_n(Line::default(), spare));
            top = top.saturating_add(u16::try_from(spare).unwrap_or_default());
            room -= spare;
        }
        let running = match &entry {
            SidebarEntry::Row(row) => match (row.standing, &row.shelf) {
                (
                    Some(SessionStanding::Working),
                    SidebarShelf::Active {
                        working_since: Some(since),
                        ..
                    },
                )
                | (
                    Some(SessionStanding::Monitoring),
                    SidebarShelf::Active {
                        monitoring_since: Some(since),
                        ..
                    },
                ) => Some((row.reference.clone(), *since)),
                _ => None,
            },
            _ => None,
        };
        let standing = entry.standing();
        let focused = driving && entry.is_focused();
        let target = entry.target();
        let mut drawn = sidebar_entry_lines(entry, width, now, driving, theme, state);
        // The last entry is cut to the lines left at the column's foot.
        drawn.truncate(room);
        room -= drawn.len();
        let bottom = top.saturating_add(u16::try_from(drawn.len()).unwrap_or_default());
        if let Some(standing) = standing {
            rails.push(StandingRail {
                running,
                rows: top..bottom,
                standing,
                focused,
            });
        }
        if let Some(target) = target {
            rows.push(SidebarSpan {
                rows: top..bottom,
                columns: None,
                target,
            });
        }
        top = bottom;
        lines.extend(drawn);
    }
    (lines, rows, rails)
}

/// The Sidebar's search box, standing at the top of the column whether or not
/// the reader is searching, so the way to narrow a long list is always in
/// view. It is labelled the way the session picker's search line is, because
/// it is the same act on the same body of work — but the query itself is
/// drawn plainly rather than subdued, because unlike the picker's the Sidebar
/// stands open while the reader works elsewhere, and what it is narrowed to
/// has to be legible at a glance.
fn sidebar_search_line(query: &str, width: usize, theme: &Theme) -> Line<'static> {
    const LABEL: &str = "Search: ";
    Line::from(vec![
        Span::styled(LABEL, theme.text.subdued),
        Span::styled(
            tail_to_width(query, width.saturating_sub(LABEL.width())),
            theme.text.primary,
        ),
    ])
}

/// The last `width` columns of `text`, and the whole of it where it fits. This
/// is what a line being typed into shows, rather than the leading columns
/// every other line shows: a reader watches the end of what they are writing,
/// and the Sidebar's box is narrow enough that a query of any length would
/// otherwise run off where they cannot see it.
fn tail_to_width(text: &str, width: usize) -> String {
    let mut tail = String::new();
    let mut taken = 0;
    for character in text.chars().rev() {
        taken += UnicodeWidthChar::width(character).unwrap_or(0);
        if taken > width {
            break;
        }
        tail.insert(0, character);
    }
    tail
}

/// One entry of the Sidebar's body: a Session, recovering Remote, affordance,
/// or the rule between the two shelves.
fn sidebar_entry_lines(
    entry: SidebarEntry<'_>,
    width: usize,
    now: u64,
    driving: bool,
    theme: &Theme,
    state: &TuiState,
) -> Vec<Line<'static>> {
    match entry {
        SidebarEntry::Spacer => vec![Line::default()],
        SidebarEntry::Heading {
            total,
            expanded,
            focused,
        } => {
            let chevron = if expanded { "▾" } else { "▸" };
            let label = format!("{chevron} {}", sidebar_words::SETTLED);
            let right = width.saturating_sub(label.width()).max(2);
            vec![sidebar_plain_line(
                &format!("{label}{total:>right$}"),
                width,
                sidebar_focus_style(focused, driving, theme),
                theme.text.subdued,
            )]
        }
        SidebarEntry::Unreachable(remote) => {
            sidebar_unreachable_lines(remote, width, driving, theme, state)
        }
        SidebarEntry::Withheld(remote) => {
            // Read off the same access that withholds them.
            let mark = state
                .model
                .access_on(remote.origin)
                .barred()
                .map_or("", Barred::marker);
            let room = width.saturating_sub(mark.width() + 1);
            let name = truncate_to_width(remote.name, room);
            vec![sidebar_plain_line(
                &format!("{name} {mark}"),
                width,
                sidebar_focus_style(remote.focused, driving, theme),
                theme.text.subdued,
            )]
        }
        SidebarEntry::ShowMore(more) => vec![sidebar_show_more_line(more, width, driving, theme)],
        SidebarEntry::Scope(scope) => vec![sidebar_scope_line(&scope, width, driving, theme)],
        SidebarEntry::Row(row) => match row.shelf {
            SidebarShelf::Active {
                density,
                workspace,
                updated_at,
                working_since,
                monitoring_since,
                ..
            } => sidebar_active_row_lines(
                row,
                SidebarLocation {
                    workspace: workspace
                        .map(|path| state.workspace_name(&row.reference.origin, path))
                        .unwrap_or_default(),
                    remote_glyph: row
                        .reference
                        .origin
                        .remote_name()
                        .map_or(shaman_icons::MONITOR, |remote| remote_glyph(state, remote)),
                },
                sidebar_words::active_slot(
                    row.standing,
                    sidebar_words::Liveness {
                        working_since,
                        monitoring_since,
                    },
                    updated_at,
                    now,
                )
                .to_string(),
                ActiveRowDrawing {
                    density,
                    badge: sidebar_row_badge(state, row),
                    width,
                    driving,
                    show_icons: state.settings().appearance.show_icons,
                },
                theme,
            ),
            SidebarShelf::Settled { ended_at } => {
                vec![sidebar_settled_row_line(
                    row,
                    ended_at,
                    // What is committed and not pushed is no longer waited on
                    // once the work is set aside.
                    sidebar_row_badge(state, row)
                        .filter(|badge| matches!(badge, RowBadge::PullRequest { .. })),
                    width,
                    now,
                    driving,
                    theme,
                )]
            }
        },
    }
}

/// An Unreachable Remote's slim row: its name and its mark, the name giving
/// way first where the column is narrow, so the mark always stands. Where a
/// login is what it waits on, its offer to try again says so on a line of
/// its own beneath, since pressing it then leads to that login rather than a
/// retry.
fn sidebar_unreachable_lines(
    remote: SidebarUnreachable<'_>,
    width: usize,
    driving: bool,
    theme: &Theme,
    state: &TuiState,
) -> Vec<Line<'static>> {
    const MARK: &str = " [unreachable]";
    let style = sidebar_focus_style(remote.focused, driving, theme);
    let name = truncate_to_width(remote.name, width.saturating_sub(MARK.width()));
    let mut lines = vec![sidebar_plain_line(
        &format!("{name}{MARK}"),
        width,
        style,
        theme.text.subdued,
    )];
    if remote.login_needed {
        lines.push(sidebar_plain_line(
            &format!(
                "  {}",
                unreachable_reason::offer(
                    state,
                    &crate::protocol::Origin::Remote(remote.name.to_owned())
                )
            ),
            width,
            style,
            theme.text.subdued,
        ));
    }
    lines
}

/// The Workspace selector: what the Sidebar is narrowed to, with the affordance
/// that opens its entries — the same one the settings panel opens a row's
/// choices with, because it is the same gesture on the same kind of list — and,
/// at the right of the line, the new-Session affordance that opens the Landing
/// in the current Workspace.
///
/// The two share the line and are highlighted apart, each within its own
/// columns, because the reader is on one or the other and the frame has to say
/// which.
fn sidebar_selector_line(
    selector: &SidebarSelectorView,
    width: usize,
    driving: bool,
    theme: &Theme,
) -> Line<'static> {
    let affordance = if selector.open { "▾ " } else { "▸ " };
    Line::from(vec![
        sidebar_plain_span(
            &format!("{affordance}{}", selector.label),
            width.saturating_sub(NEW_SESSION.width()),
            sidebar_focus_style(selector.focused, driving, theme),
            theme.text.subdued,
        ),
        sidebar_plain_span(
            NEW_SESSION,
            NEW_SESSION.width(),
            sidebar_focus_style(selector.new_session_focused, driving, theme),
            theme.text.subdued,
        ),
    ])
}

/// One scope the open selector offers, stepped in past the affordance that
/// opened it, a Remote's followed quietly by what it lets this side do. The
/// scope in force is accented, the way the Session the reader has open is:
/// both say "you are already here".
fn sidebar_scope_line(
    scope: &SidebarScopeEntry,
    width: usize,
    driving: bool,
    theme: &Theme,
) -> Line<'static> {
    let label = match scope.icon {
        Some(icon) => format!("{icon} {}", scope.label),
        None => scope.label.clone(),
    };
    let label = format!("  {label}");
    let selected = sidebar_focus_style(scope.focused, driving, theme);
    let named = match scope.access {
        Some(_) => label.width().min(width),
        None => width,
    };
    let mut spans = vec![sidebar_plain_span(
        &label,
        named,
        selected,
        if scope.chosen {
            theme.accent.primary
        } else {
            theme.text.primary
        },
    )];
    if let Some(access) = &scope.access {
        spans.push(sidebar_plain_span(
            &format!(" · {access}"),
            width - named,
            selected,
            theme.text.subdued,
        ));
    }
    Line::from(spans)
}

/// The row closing a settled shelf with more under it, saying how much one ask
/// would bring into view. It is drawn as a row rather than as a rule, because
/// it is one the reader can stand on and act on.
fn sidebar_show_more_line(
    more: SidebarShowMore,
    width: usize,
    driving: bool,
    theme: &Theme,
) -> Line<'static> {
    sidebar_plain_line(
        &sidebar_words::show_more(more.count),
        width,
        sidebar_focus_style(more.focused, driving, theme),
        theme.text.subdued,
    )
}

/// One run of a Sidebar line carrying nothing but a label: padded out to the
/// columns it is given, so a row the reader is on reads as one block rather
/// than as lit text, and cut rather than wrapped where the label is longer than
/// those columns.
fn sidebar_plain_span(
    label: &str,
    width: usize,
    selected: Option<Style>,
    unselected: Style,
) -> Span<'static> {
    Span::styled(
        pad_to_width(&truncate_to_width(label, width), width),
        selected.unwrap_or(unselected),
    )
}

/// A whole line of the Sidebar drawn that way, the column wide. Every row with
/// no right slot to lay out and nothing sharing its line is drawn here; the
/// selector's line, which is shared, lays out two spans of its own.
fn sidebar_plain_line(
    label: &str,
    width: usize,
    selected: Option<Style>,
    unselected: Style,
) -> Line<'static> {
    Line::from(sidebar_plain_span(label, width, selected, unselected))
}

/// Where an active Session's work lives, as its Sidebar row names it: the
/// Workspace's name, and the glyph its Remote, if it has one, is drawn
/// beside.
struct SidebarLocation {
    workspace: String,
    remote_glyph: char,
}

/// What the row of a listed Session says of its work: the pull request it is
/// told by, or what its branch holds that nobody else has.
fn sidebar_row_badge(state: &TuiState, row: SidebarRow<'_>) -> Option<RowBadge> {
    let listed = state.model.sidebar().listed_session(row.reference)?;
    state
        .model
        .row_badge(&row.reference.origin, listed.readable()?)
}

/// How an active Session's row is drawn.
struct ActiveRowDrawing {
    density: SidebarRowDensity,
    badge: Option<RowBadge>,
    width: usize,
    driving: bool,
    show_icons: bool,
}

/// One active Session, over as many lines as its density gives it. Three say
/// where the work lives beside what its right slot reads, then what the work
/// is, then its current checkout; two say what it is beside the slot, then its
/// checkout; and one says what it is beside the slot alone. What is said of
/// its pull request stands at the right of the last of them.
fn sidebar_active_row_lines(
    row: SidebarRow<'_>,
    location: SidebarLocation,
    slot: String,
    drawing: ActiveRowDrawing,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let ActiveRowDrawing {
        density,
        badge,
        width,
        driving,
        show_icons,
    } = drawing;
    let highlight = sidebar_row_style(row, driving, theme);
    let marked = density == SidebarRowDensity::Detailed;
    let badge = badge.map(|badge| pull_requests::row_badge(badge, marked, highlight, theme));
    let badge_width = badge.as_ref().map_or(0, |badge| badge.width() + 1);
    let checkout = |badge: Option<Span<'static>>| {
        let room = width.saturating_sub(badge_width);
        let mut line = sidebar_plain_line(
            &sidebar_checkout_label(row.shelf, room, show_icons),
            room,
            highlight,
            theme.text.subdued,
        );
        if let Some(badge) = badge {
            line.push_span(Span::styled(" ", highlight.unwrap_or_default()));
            line.push_span(badge);
        }
        line
    };
    match density {
        SidebarRowDensity::Detailed => {}
        SidebarRowDensity::Balanced => {
            return vec![
                sidebar_slotted_title_line(row, &slot, width, highlight, theme),
                checkout(badge),
            ];
        }
        SidebarRowDensity::Compact => {
            return vec![sidebar_badged_title_line(
                row, badge, &slot, width, highlight, theme,
            )];
        }
    }
    let label_style = highlight.unwrap_or(theme.text.subdued);
    let SidebarLocation {
        workspace,
        remote_glyph,
    } = location;
    let workspace_icon = match row.shelf {
        SidebarShelf::Active { workspace_icon, .. } => workspace_icon,
        SidebarShelf::Settled { .. } => None,
    };
    let workspace = if workspace.is_empty() {
        workspace
    } else {
        icon_label(
            show_icons,
            workspace_icon.unwrap_or(shaman_icons::FOLDER),
            &workspace,
        )
    };
    let location = row
        .reference
        .origin
        .remote_name()
        .map(|remote| icon_label(show_icons, remote_glyph, remote))
        .into_iter()
        .chain((!workspace.is_empty()).then_some(workspace))
        .collect::<Vec<_>>()
        .join(" · ");
    vec![
        sidebar_slotted_line(&location, label_style, &slot, width, highlight, theme),
        sidebar_title_line(
            SidebarRow {
                remote: None,
                ..row
            },
            width,
            highlight,
            theme,
        ),
        checkout(badge),
    ]
}

/// The Session footer's line saying `error`, `width` columns wide, followed by
/// the Agent Selection where it leaves room. A pending Move's destination that
/// does not fit keeps its end, as other path rows do.
fn session_footer_error(error: &str, agent: &str, width: usize) -> String {
    let whole = format!("Error: {error} · {agent}");
    if whole.width() <= width {
        return whole;
    }
    match error.strip_prefix(super::state::MOVE_PENDING_SAID) {
        Some(destination) => {
            let said = format!("Error: {}", super::state::MOVE_PENDING_SAID);
            let room = width.saturating_sub(said.width());
            format!("{said}{}", truncate_from_left_to_width(destination, room))
        }
        None => whole,
    }
}

/// The line beneath an active row's Title: its Checkout State, and where a
/// pending Move will take the Session, which is the one to keep where the
/// column cannot hold both.
fn sidebar_checkout_label(shelf: SidebarShelf<'_>, width: usize, show_icons: bool) -> String {
    let SidebarShelf::Active {
        checkout_state,
        pending_move,
        ..
    } = shelf
    else {
        return String::new();
    };
    let checkout = checkout_state
        .and_then(CheckoutStateReading::of)
        .map(|reading| reading.drawn_in_a_sidebar_row(width, show_icons))
        .unwrap_or_default();
    let Some(destination) = pending_move else {
        return checkout;
    };
    let bound_for = sidebar_words::bound_for(destination);
    if checkout.is_empty() || checkout.width() + 1 + bound_for.width() > width {
        bound_for
    } else {
        format!("{checkout} {bound_for}")
    }
}

/// How the TUI draws a Checkout State the model reads
/// ([`CheckoutStateReading`]): cut to the columns a surface has, and led by
/// the Icon Catalog's glyph for what HEAD stands on where Icons are shown.
trait CheckoutStateDrawing {
    /// As a Sidebar row's line beneath its Title draws it, `width` columns
    /// wide: led by a glyph saying what HEAD stands on while Icons are shown,
    /// and otherwise in words alone, a linked Worktree's own label kept
    /// standing where a long branch name is cut.
    fn drawn_in_a_sidebar_row(self, width: usize, show_icons: bool) -> String;

    /// The reading led by the glyph for what HEAD stands on where Icons are
    /// shown, which also tells a linked Worktree apart; an unreadable one is
    /// said in words either way.
    fn context(self, show_icons: bool) -> String;

    /// `context`, cut from the middle of what HEAD stands on to fit `width`.
    fn context_cut_to(self, show_icons: bool, width: usize) -> String;
}

impl CheckoutStateDrawing for CheckoutStateReading<'_> {
    fn drawn_in_a_sidebar_row(self, width: usize, show_icons: bool) -> String {
        if show_icons {
            return self.context(true);
        }
        CheckoutStateLabel::spell(self, CheckoutStateForm::Standing).truncated(width)
    }

    fn context(self, show_icons: bool) -> String {
        let label = CheckoutStateLabel::spell(self, CheckoutStateForm::Standing);
        match self.glyph().filter(|_| show_icons) {
            Some(icon) => icon_label(true, icon, &label.state),
            None => label.text(),
        }
    }

    fn context_cut_to(self, show_icons: bool, width: usize) -> String {
        let label = CheckoutStateLabel::spell(self, CheckoutStateForm::Standing);
        match self.glyph().filter(|_| show_icons) {
            Some(icon) => {
                let lead_width = icon_label(true, icon, "").width();
                let state =
                    truncate_middle_to_width(&label.state, width.saturating_sub(lead_width));
                icon_label(true, icon, &state)
            }
            None => label.truncated_in_middle(width),
        }
    }
}

/// A Checkout State's words cut to the columns a surface has, the state
/// giving way and a linked Worktree's own label kept standing.
trait CheckoutStateCut {
    fn truncated(&self, width: usize) -> String;
    fn truncated_in_middle(&self, width: usize) -> String;
}

impl CheckoutStateCut for CheckoutStateLabel {
    fn truncated(&self, width: usize) -> String {
        format!(
            "{}{}",
            truncate_to_width(&self.state, width.saturating_sub(self.suffix.width())),
            self.suffix
        )
    }

    fn truncated_in_middle(&self, width: usize) -> String {
        format!(
            "{}{}",
            truncate_middle_to_width(&self.state, width.saturating_sub(self.suffix.width())),
            self.suffix
        )
    }
}

fn icon_label(show_icons: bool, icon: char, label: &str) -> String {
    if show_icons {
        format!("{icon} {label}")
    } else {
        label.to_owned()
    }
}

/// One Session set aside, as the single slim line the settled shelf gives it:
/// what the work was, and how long ago it ended.
fn sidebar_settled_row_line(
    row: SidebarRow<'_>,
    ended_at: SessionTimestamp,
    badge: Option<RowBadge>,
    width: usize,
    now: u64,
    driving: bool,
    theme: &Theme,
) -> Line<'static> {
    let highlight = sidebar_row_style(row, driving, theme);
    let slot = sidebar_words::compact_age(ended_at, now).to_string();
    let badge = badge.map(|badge| pull_requests::row_badge(badge, false, highlight, theme));
    sidebar_badged_title_line(row, badge, &slot, width, highlight, theme)
}

/// A row of one line: its Title, and at the right what is said of its pull
/// request, where anything is, before its slot.
fn sidebar_badged_title_line(
    row: SidebarRow<'_>,
    badge: Option<Span<'static>>,
    slot: &str,
    width: usize,
    highlight: Option<Style>,
    theme: &Theme,
) -> Line<'static> {
    let Some(badge) = badge else {
        return sidebar_slotted_title_line(row, slot, width, highlight, theme);
    };
    let held = badge.width() + 1 + slot.width();
    let mut line = sidebar_title_line(row, width.saturating_sub(held + 1), highlight, theme);
    let gap = width.saturating_sub(line.width() + held);
    line.push_span(Span::styled(" ".repeat(gap), highlight.unwrap_or_default()));
    line.push_span(badge);
    line.push_span(Span::styled(
        format!(" {slot}"),
        highlight.unwrap_or(theme.text.subdued),
    ));
    line
}

/// A Sidebar line with a label down its left and its slot's reading in the
/// right, the two held apart by the whole of what the column has left. Both
/// shelves lay their right slot out this way, so both lay it out here: an
/// active row's Workspace beside what its work is doing, a settled row's Title
/// beside when its work ended.
fn sidebar_slotted_line(
    label: &str,
    label_style: Style,
    slot: &str,
    width: usize,
    selected: Option<Style>,
    theme: &Theme,
) -> Line<'static> {
    let label = truncate_to_width(label, width.saturating_sub(slot.width() + 1));
    let gap = " ".repeat(width.saturating_sub(label.width() + slot.width()));
    Line::from(vec![
        Span::styled(label, label_style),
        Span::styled(gap, selected.unwrap_or_default()),
        Span::styled(slot.to_owned(), selected.unwrap_or(theme.text.subdued)),
    ])
}

/// How a Sidebar entry the keys are on is drawn, and `None` for every other
/// entry — including that same entry once the keys have gone.
///
/// Row focus is drawn whole, so it reads as one block rather than as lines
/// that happen to be lit, and it is drawn only while the Sidebar is the
/// surface the keys reach. There is no dim second state: a mark left standing
/// after the reader went back to writing would be the column claiming
/// something Enter no longer means.
fn sidebar_focus_style(focused: bool, driving: bool, theme: &Theme) -> Option<Style> {
    (focused && driving).then_some(theme.selection.focused)
}

/// How the selected row of a surface that keeps a selection is drawn, and
/// `None` for every other row. It is drawn whole, so it reads as one block
/// rather than as lit text, and it keeps a dimmed highlight while the keys are
/// on some other part of the surface, because it is still the row they would
/// act on once they come back — which is what tells a list apart from one the
/// arrows cannot reach.
///
/// The Sidebar keeps no such selection: its row focus goes with the keys, and
/// it is drawn through [`sidebar_focus_style`] instead.
fn selection_style(selected: bool, focused: bool, theme: &Theme) -> Option<Style> {
    selected.then_some(if focused {
        theme.selection.focused
    } else {
        theme.selection.unfocused
    })
}

/// What a Session is called in the Sidebar: its Icon, where it has one, and
/// then its Title — followed, where the client could not read the Session, by
/// the marker saying so. The marker's columns are held back before the Title
/// is cut, so however long the Title the reason the row cannot be opened stays
/// on show. `width` is the columns the whole name has to spend.
fn sidebar_title_parts(row: SidebarRow<'_>, width: usize) -> (String, Vec<String>) {
    let title = if row.title_pending {
        shaman_client_model::header::INITIALISING_TITLE.to_owned()
    } else {
        match row.icon {
            Some(icon) => format!("{icon} {}", row.title),
            None => row.title.to_owned(),
        }
    };
    let mut tags = row
        .remote
        .map(|remote| format!("[{remote}]"))
        .into_iter()
        .collect::<Vec<_>>();
    if row.unreadable {
        tags.push(sidebar_words::UNREADABLE_MARKER.to_owned());
    }
    let tags_width = tags.iter().map(|tag| tag.width() + 1).sum::<usize>();
    (
        truncate_to_width(&title, width.saturating_sub(tags_width)),
        tags,
    )
}

/// A Session Title and its fixed tags. Tags spend their columns before the
/// Title, so narrowing a frame can shorten the name but never erase the
/// Origin or unreadable marker that explains the row.
fn sidebar_title_line(
    row: SidebarRow<'_>,
    width: usize,
    highlight: Option<Style>,
    theme: &Theme,
) -> Line<'static> {
    let title_style = sidebar_title_style(row, highlight, theme);
    let tag_style = highlight.unwrap_or_default().patch(theme.text.subdued);
    let (title, tags) = sidebar_title_parts(row, width);
    let used = title.width() + tags.iter().map(|tag| tag.width() + 1).sum::<usize>();
    let mut spans = vec![Span::styled(title, title_style)];
    spans.extend(
        tags.into_iter()
            .map(|tag| Span::styled(format!(" {tag}"), tag_style)),
    );
    spans.push(Span::styled(
        " ".repeat(width.saturating_sub(used)),
        highlight.unwrap_or_default(),
    ));
    Line::from(spans)
}

fn sidebar_slotted_title_line(
    row: SidebarRow<'_>,
    slot: &str,
    width: usize,
    highlight: Option<Style>,
    theme: &Theme,
) -> Line<'static> {
    let label_width = width.saturating_sub(slot.width() + 1);
    let mut line = sidebar_title_line(row, label_width, highlight, theme);
    let label_width = line.width();
    line.spans.push(Span::styled(
        " ".repeat(width.saturating_sub(label_width + slot.width())),
        highlight.unwrap_or_default(),
    ));
    line.spans.push(Span::styled(
        slot.to_owned(),
        highlight.unwrap_or(theme.text.subdued),
    ));
    line
}

/// How a Sidebar row is drawn. Only focus paints the row itself; which Session
/// is open is carried by its Title instead.
fn sidebar_row_style(row: SidebarRow<'_>, driving: bool, theme: &Theme) -> Option<Style> {
    sidebar_focus_style(row.focused, driving, theme)
}

/// How a Session's name is drawn where no highlight covers the row: subdued
/// for one the client could not read or whose Remote is recovering, and plain
/// otherwise.
///
/// Row focus supplies the background. A readable open Session patches the
/// accent foreground over either base, while unreadable and recovering rows
/// stay subdued so their warning is never disguised as ordinary work. Where
/// the accent is the focus block's own colour, the open Title keeps the
/// block's text foreground instead of vanishing into it.
fn sidebar_title_style(row: SidebarRow<'_>, highlight: Option<Style>, theme: &Theme) -> Style {
    let unavailable = row.unreadable || row.recovering;
    let subdued = unavailable || row.title_pending;
    let style = highlight.unwrap_or(if subdued {
        theme.text.subdued
    } else {
        theme.text.primary
    });
    let accent_vanishes = theme
        .selection
        .open_title
        .fg
        .is_some_and(|fg| style.bg == Some(fg));
    if row.open && !subdued && !accent_vanishes {
        style.patch(theme.selection.open_title)
    } else {
        style
    }
}

/// `text` with enough trailing spaces to fill `width` columns, so a line that
/// carries a background carries it the whole way across.
fn pad_to_width(text: &str, width: usize) -> String {
    let mut padded = text.to_owned();
    padded.push_str(&" ".repeat(width.saturating_sub(text.width())));
    padded
}

/// Where the Session written here would execute, said exactly as the Landing
/// says it: the path, its Checkout State as a Sidebar row reads it, and — while
/// the intent is pending — that a new checkout will be made on submit instead.
///
/// The Landing and the Provisional Session share it word for word, because the
/// Provisional Session is drawn from the very reading the Landing was showing
/// when the Prompt was submitted.
///
/// It fits `width` by giving up the path's front first: what follows the path
/// is what the reader acts on, and a path keeps its most telling end, as a
/// Workspace Picker row's does.
fn execution_context(state: &TuiState, show_icons: bool, width: usize) -> String {
    fit_execution_readings(execution_readings(state, show_icons, width), width).0
}

/// The columns the Workspace keeps on the execution line whatever the machine
/// before it is called: enough for the end of a path to be known by.
const WORKSPACE_KEEPS: usize = 12;

/// One reading on the execution line, and what a press on it invokes where
/// the Landing makes it a way in: `None` for the parts that are not choices.
struct ExecutionReading {
    text: String,
    press: Option<SemanticInvocation>,
}

impl ExecutionReading {
    fn inert(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            press: None,
        }
    }

    fn pressable(text: impl Into<String>, press: impl Into<SemanticInvocation>) -> Self {
        Self {
            text: text.into(),
            press: Some(press.into()),
        }
    }
}

/// The readings [`execution_context`] says, in order, with the Workspace's
/// path already cut to leave the rest of the line `width`. The machine before
/// it is cut only once the path is down to [`WORKSPACE_KEEPS`] columns, which
/// are its own whatever the machine is called.
///
/// The Workspace is a way into the Workspace Picker, the Checkout State and a
/// pending Worktree intent into the Worktree Selector, and the subdirectory
/// into the Directory Browser, which roots itself at the Execution Directory
/// that subdirectory names, and the machine into `/connect`. The separators,
/// the unavailable markers an Execution Directory or a Checkout State that
/// cannot be read wears, and the Spinner of a resolution still in flight are
/// not choices.
fn execution_readings(state: &TuiState, show_icons: bool, width: usize) -> Vec<ExecutionReading> {
    use shaman_client_model::landing::LandingReading;
    // Each reading after the Workspace is parted from the one before by a dot;
    // what each says and which are ways in is the model's.
    let mut machine = None;
    let mut workspace = None;
    let mut trailing = Vec::new();
    for reading in state.model.landing_readings() {
        let press = reading.press();
        let said = |text: String| match press {
            Some(press) => ExecutionReading::pressable(text, press),
            None => ExecutionReading::inert(text),
        };
        match reading {
            LandingReading::Machine { origin, label } => {
                let glyph = origin
                    .remote_name()
                    .map_or(shaman_icons::MONITOR, |name| remote_glyph(state, name));
                machine = Some(said(icon_label(show_icons, glyph, &label)));
            }
            LandingReading::Workspace {
                workspace: chosen,
                label,
            } => workspace = Some((chosen, label, press)),
            // A Workspace whose Server has yet to answer for it is named with
            // the Spinner a reading on its way carries, where its Checkout
            // State will stand.
            LandingReading::Resolving => trailing.push(ExecutionReading::inert(format!(
                " · {}",
                spinner::frame(state.spinner_frame / 3)
            ))),
            LandingReading::Unavailable => trailing.push(ExecutionReading::inert(" · unavailable")),
            LandingReading::Checkout(checkout) => {
                trailing.push(ExecutionReading::inert(" · "));
                trailing.push(said(checkout.context(show_icons)));
            }
            LandingReading::Subdirectory(path) => {
                trailing.push(ExecutionReading::inert(" · "));
                trailing.push(said(icon_label(show_icons, NF_FA_FOLDER_TREE, &path)));
            }
            LandingReading::WorktreeIntent => {
                trailing.push(ExecutionReading::inert(" · "));
                trailing.push(said(icon_label(
                    show_icons,
                    shaman_icons::WORKTREE,
                    "New worktree on submit",
                )));
            }
            LandingReading::ChooseWorkingCopy => {
                trailing.push(ExecutionReading::inert(" · "));
                trailing.push(said("Choose a working copy to start a session".to_owned()));
            }
            // It stands in the Workspace's place, and so is parted from
            // nothing but the machine.
            LandingReading::ChooseWorkspace => trailing.push(said(
                shaman_client_model::landing::CHOOSE_WORKSPACE.to_owned(),
            )),
        }
    }
    let trailing_width = trailing
        .iter()
        .map(|reading| reading.text.width())
        .sum::<usize>();
    let mut readings = Vec::new();
    let workspace = workspace.map(|(workspace, label, press)| {
        let icon = workspace
            .icon
            .as_deref()
            .and_then(shaman_icons::glyph)
            .unwrap_or(shaman_icons::FOLDER);
        (icon, label, press)
    });
    let mut budget = width.saturating_sub(trailing_width);
    let mut workspace_keeps = 1;
    if let Some(mut machine) = machine {
        let tag = state
            .model
            .access_in_view()
            .tag()
            .map_or_else(String::new, |tag| format!(" [{tag}]"));
        let room = width.saturating_sub(tag.width() + " · ".width());
        workspace_keeps = workspace
            .as_ref()
            .map_or(trailing_width, |(icon, label, _)| {
                icon_label(show_icons, *icon, label).width()
            })
            .min(WORKSPACE_KEEPS)
            .min(room / 2);
        machine.text = truncate_to_width(&machine.text, room - workspace_keeps);
        budget = budget.saturating_sub(machine.text.width() + tag.width() + " · ".width());
        readings.push(machine);
        readings.push(ExecutionReading::inert(tag));
        readings.push(ExecutionReading::inert(" · "));
    }
    if let Some((icon, label, press)) = workspace {
        let path_budget = budget
            .max(workspace_keeps)
            .saturating_sub(icon_label(show_icons, icon, "").width())
            .max(1);
        let path = truncate_from_left_to_width(&label, path_budget);
        let text = icon_label(show_icons, icon, &path);
        readings.push(match press {
            Some(press) => ExecutionReading::pressable(text, press),
            None => ExecutionReading::inert(text),
        });
    }
    readings.extend(trailing);
    readings
}

/// The execution line `readings` make, fitted to `width`, beside the columns
/// each reading a press may land on stands in, counted from the line's start.
/// A reading the fitting cut short answers only over what is left of it, and
/// one it cut away entirely answers nowhere.
fn fit_execution_readings(
    readings: Vec<ExecutionReading>,
    width: usize,
) -> (String, Vec<(std::ops::Range<usize>, SemanticInvocation)>) {
    let whole = readings
        .iter()
        .map(|reading| reading.text.as_str())
        .collect::<String>();
    let line = truncate_to_width(&whole, width);
    // What the fitting kept of the readings themselves, short of the one
    // marker saying it cut them.
    let kept = match line.strip_suffix('…') {
        Some(kept) if line != whole => kept.width(),
        _ => line.width(),
    };
    let mut start = 0;
    let mut presses = Vec::new();
    for reading in readings {
        let end = start + reading.text.width();
        if let Some(press) = reading.press
            && start < kept
        {
            presses.push((start..end.min(kept), press));
        }
        start = end;
    }
    (line, presses)
}

fn render_landing(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    slots: &RenderSlots,
    theme: &Theme,
) -> RenderedComposer {
    let show_icons = state.settings().appearance.show_icons;
    let detail = ResponsiveDetail::for_width(area.width);
    let footer_detail = detail.secondary_only_when(area.height >= LANDING_DETAILS_MINIMUM_HEIGHT);
    let footer_width = area
        .width
        .saturating_sub(horizontal_padding(area.width).saturating_mul(2));
    // At minimum height, the composer and Workspace need all four rows above
    // the footer. Carry submission errors in the footer to keep input usable.
    let footer_error = state
        .model
        .composer_notice()
        .filter(|_| area.height == MINIMUM_TERMINAL_HEIGHT);
    let context = match &footer_error {
        Some(error) => vec![SlotText::new(
            format!("Error: {error}"),
            theme.form_field.invalid,
        )],
        None => {
            let mut readings = agent_selection_readings(state, footer_detail, theme.text.subdued);
            // The posture a Session begun here would run under is said where a
            // limit lowers what the Server's Setting gives.
            if let Some(posture) = state
                .model
                .landing_posture()
                .filter(|posture| posture.capped)
            {
                let said = format!(" · {}", posture.words);
                readings.push(SlotText::new(said, theme.text.subdued));
            }
            readings
        }
    };
    let footer = slots.landing_footer(&LandingFooterSlotContext {
        width: footer_width,
        context,
        connection: SlotText::new(
            connection_status_text(state, footer_detail),
            status_style(state, theme),
        ),
        update: update::indicator(state, theme),
    });
    let [main, footer_area] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(footer.height())]).areas(area);
    let content = horizontally_inset(main, horizontal_padding(area.width));
    let key = state.composer_key();
    let (text, composer_cursor, bindings) = state.composers().presentation(&key);
    let composer_text = text.as_ref();
    let attachments = state
        .composers()
        .attachment_rows(key.clone(), &state.attachment_previews);
    let read_only = read_only_lines(state, 72_u16.min(content.width), theme);
    let composer_height = match &read_only {
        Some(lines) => u16::try_from(lines.len()).unwrap_or(u16::MAX),
        None => composer_block_height(
            area.height,
            72_u16.min(content.width),
            composer_text,
            composer_cursor,
            attachments.row_count(),
        ),
    };
    // A refusal may name a Remote and say what to do, so it takes the Rows it
    // wraps to, short of those the composer and the execution line need.
    let error = state
        .model
        .composer_notice()
        .filter(|_| footer_error.is_none())
        .map_or_else(Vec::new, |error| {
            let room = usize::from(content.height.saturating_sub(4)).clamp(1, 3);
            let mut lines =
                wrapped_lines(&error, 72_u16.min(content.width), theme.form_field.invalid);
            lines.truncate(room);
            lines
        });
    let error_height = u16::try_from(error.len()).unwrap_or(u16::MAX);
    let workspace_height = 1;
    // What the next Session begins from stands on the composer, whole or not
    // at all: a Session is asked no words of it its reader was not shown.
    let issue = issues::landing_issue_rows(state, usize::from(72_u16.min(content.width)), theme)
        .map(|issue| (u16::try_from(issue.rows.len()).unwrap_or(u16::MAX), issue))
        .filter(|(rows, _)| {
            content.height
                >= composer_height
                    .min(3)
                    .saturating_add(error_height + workspace_height)
                    .saturating_add(*rows)
        });
    state.issues.landing_shown.set(issue.is_some());
    let issue_height = issue.as_ref().map_or(0, |(rows, _)| *rows);
    let pull_request =
        pull_requests::landing_rows(state, usize::from(72_u16.min(content.width)), theme)
            .map(|held| (u16::try_from(held.rows.len()).unwrap_or(u16::MAX), held))
            .filter(|(rows, _)| {
                content.height
                    >= composer_height
                        .min(3)
                        .saturating_add(error_height + workspace_height + issue_height)
                        .saturating_add(*rows)
            });
    state.work.landing_shown.set(pull_request.is_some());
    // Both stand above the composer, and leave it what room there is.
    let issue_height = issue_height + pull_request.as_ref().map_or(0, |(rows, _)| *rows);
    let composer_height = composer_height.min(
        content
            .height
            .saturating_sub(error_height + issue_height + workspace_height)
            .max(1),
    );
    let logo_width = LANDING_LOGO
        .iter()
        .map(|line| line.width())
        .max()
        .unwrap_or(0) as u16;
    let logo_height = LANDING_LOGO.len() as u16;
    let brand_height = logo_height + 1;
    let show_brand = state.settings().appearance.landing_page == LandingPage::Fancy
        && content.width >= logo_width
        && content.height
            >= composer_height + error_height + issue_height + workspace_height + brand_height;
    let panel_height = composer_height
        .saturating_add(if show_brand { brand_height } else { 0 })
        .saturating_add(error_height)
        .saturating_add(issue_height)
        .saturating_add(workspace_height);
    let panel = centered_rect(content, 72, panel_height);
    let mut row = panel.y;
    if show_brand {
        let logo_offset = (panel.width - logo_width) / 2;
        frame.render_widget(
            Paragraph::new(LANDING_LOGO.join("\n"))
                .style(theme.accent.primary.add_modifier(Modifier::BOLD)),
            Rect::new(panel.x + logo_offset, row, logo_width, logo_height),
        );
        row = row.saturating_add(brand_height);
    }
    if !error.is_empty() {
        frame.render_widget(
            Paragraph::new(error).alignment(Alignment::Center),
            Rect::new(panel.x, row, panel.width, error_height),
        );
        row = row.saturating_add(error_height);
    }
    if let Some((height, held)) = pull_request {
        let (line, columns) = held.detach;
        frame.render_widget(
            Paragraph::new(held.rows),
            Rect::new(panel.x, row, panel.width, height),
        );
        record_readings(
            state,
            row.saturating_add(u16::try_from(line).unwrap_or(u16::MAX)),
            panel.x,
            vec![(columns, SemanticCommandId::LandingPullRequestDetach.into())],
        );
        row = row.saturating_add(height);
    }
    if let Some((height, issue)) = issue {
        frame.render_widget(
            Paragraph::new(issue.rows),
            Rect::new(panel.x, row, panel.width, height),
        );
        row = row.saturating_add(height);
        record_readings(
            state,
            row.saturating_sub(1),
            panel.x,
            vec![(issue.detach, SemanticCommandId::LandingIssueDetach.into())],
        );
    }
    let composer_area = Rect::new(panel.x, row, panel.width, composer_height);
    let cursor = draw_composer_place(
        frame,
        state,
        composer_area,
        ComposerContent {
            memory: state.composers(),
            key,
            text: composer_text,
            cursor: composer_cursor,
            bindings: &bindings,
            attachments: &attachments,
            previews: &state.attachment_previews,
        },
        read_only,
        theme,
    );

    let (execution_line, presses) = fit_execution_readings(
        execution_readings(state, show_icons, usize::from(panel.width)),
        usize::from(panel.width),
    );
    let execution_row = composer_area.bottom();
    frame.render_widget(
        Paragraph::new(execution_line).style(theme.text.subdued),
        Rect::new(panel.x, execution_row, panel.width, workspace_height),
    );
    // Each reading that is a way in answers a press over the cells it was
    // drawn in.
    record_readings(state, execution_row, panel.x, presses);
    // The Spinner that line carries for a Workspace still resolving turns
    // only while the presentation tick runs.
    if state.model.resolving_workspace().is_some()
        || state.model.landing_is_being_found() && state.model.landing_server_answers()
    {
        state.session_animation_on_screen.set(true);
    }

    let presses = render_slot(
        frame,
        horizontally_inset(footer_area, horizontal_padding(area.width)),
        footer,
        theme,
    );
    state.pointable_readings.borrow_mut().extend(presses);
    RenderedComposer {
        area: composer_area,
        cursor,
        banner: 0,
    }
}

/// The Rows that stand in the composer's place, `width` wide, where its Server
/// takes no Prompt from this side: why, and how a command is begun there all the
/// same.
fn read_only_lines(state: &TuiState, width: u16, theme: &Theme) -> Option<Vec<Line<'static>>> {
    let mut lines = wrapped_lines(&state.read_only_line()?, width, theme.text.primary);
    lines.extend(wrapped_lines("/ runs a command", width, theme.text.subdued));
    Some(lines)
}

/// Draws the composer, or the Rows `read_only` that stand in its place,
/// answering where the caret goes.
fn draw_composer_place(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    content: ComposerContent<'_>,
    read_only: Option<Vec<Line<'static>>>,
    theme: &Theme,
) -> Option<Position> {
    if let Some(lines) = read_only {
        frame.render_widget(Paragraph::new(lines), area);
        return None;
    }
    let style = state.composer_border_style(theme);
    Some(render_composer(frame, area, content, style, theme))
}

/// What stands directly above the composer of a Session its Remote holds this
/// side from: why it takes no Prompt and the one step that has it take them, its
/// last Row; or, over a Subagent's line, why its Transcript is kept up to date
/// no more.
struct AccessBanner {
    lines: Vec<Line<'static>>,
    /// The columns of the last Row that take that step as they are pressed.
    step: Option<std::ops::Range<usize>>,
}

/// The banner of the open Session, `width` wide and no more than `rows` tall.
/// One whose Remote does not answer says that instead.
fn access_banner(state: &TuiState, width: u16, rows: usize, theme: &Theme) -> AccessBanner {
    let none = AccessBanner {
        lines: Vec::new(),
        step: None,
    };
    if state.model.unreachable_remote().is_some() || rows == 0 {
        return none;
    }
    let warned = |words: &str, rows: usize| {
        let mut lines = wrapped_lines(words, width, theme.feedback.warning);
        if lines.len() > rows {
            lines = vec![Line::styled(
                truncate_to_width(words, usize::from(width)),
                theme.feedback.warning,
            )];
        }
        lines
    };
    // A Subagent's Session has no composer for that to be said in place of.
    if state.model.is_subagent_session()
        && let Some(stale) = state.model.transcript_is_stale()
    {
        return AccessBanner {
            lines: warned(&stale, rows),
            step: None,
        };
    }
    let Some(above) = state.model.open_above_ceiling() else {
        return none;
    };
    let Some(lower) = above.lower else {
        return AccessBanner {
            lines: warned(&above.words, rows),
            step: None,
        };
    };
    let label = truncate_to_width(&lower.label, usize::from(width));
    let step = 0..label.width();
    let typed = !state.composers().is_empty(state.model.draft_in_view());
    // As much of the keys as there is room for, the one that takes the step
    // first; Enter takes it only with nothing typed.
    let enter = if typed { "" } else { " · Enter" };
    let others = binding_label(&CommandId::InvokeSemantic(
        SemanticCommandId::ApprovalPostureOpen,
    ));
    let keys = [format!("{enter} · {others} for others"), enter.to_owned()]
        .into_iter()
        .find(|keys| label.width() + keys.width() <= usize::from(width))
        .unwrap_or_default();
    let mut lines = if rows > 1 {
        warned(&above.words, rows - 1)
    } else {
        Vec::new()
    };
    lines.push(Line::from(vec![
        Span::styled(
            label,
            theme.accent.primary.add_modifier(Modifier::UNDERLINED),
        ),
        Span::styled(keys, theme.text.subdued),
    ]));
    AccessBanner {
        lines,
        step: Some(step),
    }
}

/// Records each of `presses` — columns counted from `left` on `row` — as a
/// reading a press there leads in by.
fn record_readings(
    state: &TuiState,
    row: u16,
    left: u16,
    presses: Vec<(std::ops::Range<usize>, SemanticInvocation)>,
) {
    let column = |offset: usize| left.saturating_add(u16::try_from(offset).unwrap_or(u16::MAX));
    state
        .pointable_readings
        .borrow_mut()
        .extend(presses.into_iter().map(|(columns, press)| {
            (
                PointableSpan::new(row, column(columns.start)..column(columns.end)),
                press,
            )
        }));
}

/// The shell a Session the reader has been carried into is drawn as until its
/// snapshot lands.
///
/// It holds the target's composer, standing where the Session view docks one,
/// and nothing else. There is no header, Transcript, Working state, usage, or
/// footer, because every one of those is read off a Session and the only
/// Session in hand is the one the reader has left. Nor is anything built from
/// the listing row that named the target: a summary is not a Session, and a
/// shell furnished from one would be telling the reader something it does not
/// know. It stays quiet for the opening threshold; after that, the loading
/// label uses the Working Indicator's shimmer until the snapshot lands.
fn render_opening_session(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    theme: &Theme,
    truecolor: bool,
) -> RenderedComposer {
    let content_column = session_content_area(area, state);
    let content_width = content_column.width;
    let key = state.composer_key();
    let read_only = read_only_lines(state, content_width, theme);
    let (text, composer_cursor, bindings) = state.composers().presentation(&key);
    let composer_text = text.as_ref();
    let attachments = state
        .composers()
        .attachment_rows(key.clone(), &state.attachment_previews);
    let desired_composer_height = match &read_only {
        Some(lines) => u16::try_from(lines.len()).unwrap_or(u16::MAX),
        None => composer_block_height(
            area.height,
            content_width,
            composer_text,
            composer_cursor,
            attachments.row_count(),
        ),
    };
    // What the Session view keeps below its Transcript and above its composer:
    // the footer's row and the Transcript's bottom margin, plus the one row of
    // Transcript the layout never squeezes away. The shell holds them all
    // empty, so a composer that grows as the reader types stops where it would
    // in the view, and the draft in it does not jump a line when the snapshot
    // lands.
    let reserved_height = SESSION_FOOTER_HEIGHT
        .saturating_add(TRANSCRIPT_BOTTOM_MARGIN)
        .saturating_add(1);
    let composer_height =
        desired_composer_height.min(area.height.saturating_sub(reserved_height).max(1));
    let [_, transcript_area, _, _, _, _, composer_area, _] = session_areas(
        area,
        0,
        0,
        0,
        0,
        composer_height,
        SESSION_FOOTER_HEIGHT.min(area.height.saturating_sub(composer_height)),
    );
    let transcript_area = in_column(transcript_area, content_column);
    let composer_area = in_column(composer_area, content_column);
    if let Some(error) = state.model.open().opening_error() {
        frame.render_widget(
            Paragraph::new(client_error_lines(error, theme)).wrap(Wrap { trim: false }),
            transcript_area,
        );
    } else if let Some(waiting) = state.model.open().waiting_for_remote_message() {
        frame.render_widget(
            Paragraph::new(Line::styled(waiting, theme.text.subdued)).wrap(Wrap { trim: false }),
            transcript_area,
        );
    } else if state.opening_loading_is_visible() {
        frame.render_widget(
            Paragraph::new(Line::from(shimmered_label_spans(
                "Loading",
                state.shimmer_clock.frame("Loading", state.spinner_frame),
                theme.text.primary,
                theme.text.subdued,
                truecolor,
            ))),
            transcript_area,
        );
        state.session_animation_on_screen.set(true);
    }
    let cursor = draw_composer_place(
        frame,
        state,
        composer_area,
        ComposerContent {
            memory: state.composers(),
            key,
            text: composer_text,
            cursor: composer_cursor,
            bindings: &bindings,
            attachments: &attachments,
            previews: &state.attachment_previews,
        },
        read_only,
        theme,
    );
    RenderedComposer {
        area: composer_area,
        cursor,
        banner: 0,
    }
}

/// The Session view a client draws for its own claim on a Session it has asked
/// for and not been answered about.
///
/// Everything in it is drawn from what the client already knows: the Prompt as
/// the user Message it will become, the Title that Prompt gives, where it would
/// execute, the Agent it would begin under, and a Working Indicator with no
/// elapsed time, because only the Server knows when Working began. It uses the
/// Session view's own layout so the Session replaces it in place rather than
/// shifting under the reader when it arrives.
///
/// Its composer is the Landing's, which is what the draft migration onto the
/// created Session's key reads from, so a draft typed while the Server is
/// answering survives the handoff.
///
/// A refusal leaves every one of those readings standing and puts a
/// client-local, transcript-shaped Error row where the Working Indicator was.
/// What a Session view is drawn from: the Session a Server answered for, or the
/// claim a client stands on until it does.
///
/// Everything the view reads that a claim cannot answer for itself is named
/// here, so both are drawn by one body and a claim is replaced in place rather
/// than giving way to a differently built view.
struct SessionSurface<'a> {
    snapshot: &'a SessionSnapshot,
    /// The composer the keys write into: the Session's own, or the Landing's
    /// while a claim waits for one, which is where the draft migration onto the
    /// created Session's key reads from.
    composer_key: DraftKey,
    interaction: &'a SessionInteraction,
    transcript: std::cell::Ref<'a, TranscriptView>,
    tail: SessionTail,
    /// Whether the view names where it would execute, as the Landing does. Only
    /// a claim does: a Session has a header that says so.
    execution_line: bool,
}

/// What stands immediately after the latest Transcript row.
enum SessionTail {
    /// Nothing: the Session is not Working and nothing was refused.
    Quiet,
    Working {
        state: WorkingState,
        /// Absent in a claim, whose Working began at a moment only the Server
        /// knows, and while stilled because its Remote stopped answering. For
        /// a Session that is Monitoring, when Monitoring began.
        working_since: Option<SessionTimestamp>,
        interrupt: Option<WorkingIndicatorInterrupt>,
        /// What a Monitoring Session waits on, already worded.
        watching: Option<String>,
        /// The Model working in the Turn under way, with its Provider, as the
        /// model names it; absent in a claim.
        model: Option<(crate::protocol::ProviderId, crate::protocol::ModelId)>,
        /// The Unreachable Remote whose silence has stilled this indicator, if any.
        stilled_remote: Option<String>,
    },
    /// A refusal this client draws itself: transcript-shaped, and never part of
    /// the Transcript.
    Refused(String),
}

/// The Session view a client draws for its own claim on a Session it has asked
/// for and not been answered about.
///
/// Everything in it is drawn from what the client already knows: the Prompt as
/// the user Message it will become, the Title that Prompt gives, where it would
/// execute, the Agent it would begin under, and a Working Indicator with no
/// elapsed time, because only the Server knows when Working began. A refusal
/// leaves every one of those readings standing and puts a client-local,
/// transcript-shaped Error row where the Working Indicator was.
fn render_provisional_session(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    slots: &RenderSlots,
    theme: &Theme,
    truecolor: bool,
) -> RenderedComposer {
    let claim = state
        .model
        .provisional()
        .expect("the provisional session renderer requires the claim it draws");
    let snapshot = state
        .provisional_snapshot()
        .expect("a provisional session draws the session it claims");
    let interaction = state
        .provisional_interaction()
        .expect("a claim keeps its own view state while it stands");
    let content_width = session_content_area(area, state).width;
    let transcript = state
        .provisional_transcript_view(&snapshot, theme, content_width)
        .expect("a provisional session projects the prompt it stands for");
    let tail = match claim.state() {
        // One its Remote does not let this side begin is not worth asking for
        // again as it was, and its Prompt is the draft's already.
        ClaimState::Refused { error } => {
            let refused = shaman_client_model::submission::creation_refused(error);
            SessionTail::Refused(if claim.can_manual_retry() {
                format!("{refused} · Enter to retry, or type a new prompt")
            } else {
                refused
            })
        }
        ClaimState::WaitingForRemote { remote, .. } => SessionTail::Refused(
            shaman_client_model::submission::creation_stopped_answering(remote),
        ),
        ClaimState::Claimed { .. } => {
            let indicator = state
                .model
                .working_indicator()
                .expect("a claimed Provisional Session carries a Working Indicator");
            SessionTail::Working {
                state: indicator.state,
                working_since: indicator.since,
                model: indicator.model,
                interrupt: state.model.working_indicator_interrupt(),
                watching: indicator.watching,
                stilled_remote: indicator.stilled_remote,
            }
        }
    };
    render_session_surface(
        frame,
        state,
        area,
        slots,
        theme,
        truecolor,
        SessionSurface {
            snapshot: &snapshot,
            composer_key: DraftKey::Landing,
            interaction,
            transcript,
            tail,
            execution_line: true,
        },
    )
}

fn render_session(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    slots: &RenderSlots,
    theme: &Theme,
    truecolor: bool,
) -> RenderedComposer {
    let snapshot = state
        .model
        .open()
        .projection()
        .expect("Session renderer requires a session")
        .snapshot();
    let session_reference = state
        .model
        .open()
        .reference()
        .expect("Session renderer requires its origin-qualified reference");
    let interaction = state
        .session_interaction(session_reference)
        .expect("Session interaction is initialized with its snapshot");
    let content_width = session_content_area(area, state).width;
    let transcript = state
        .transcript_view(theme, content_width)
        .expect("the rendered session has its projection and interaction");
    // What the indicator says, whether it is stilled by an Unreachable
    // Remote, and what interrupt guidance it offers are all the model's.
    let tail = match state.model.working_indicator() {
        None => SessionTail::Quiet,
        Some(indicator) => SessionTail::Working {
            state: indicator.state,
            working_since: indicator.since,
            interrupt: state.model.working_indicator_interrupt(),
            watching: indicator.watching,
            model: indicator.model,
            stilled_remote: indicator.stilled_remote,
        },
    };
    render_session_surface(
        frame,
        state,
        area,
        slots,
        theme,
        truecolor,
        SessionSurface {
            snapshot,
            composer_key: DraftKey::Session(session_reference.clone()),
            interaction,
            transcript,
            tail,
            execution_line: false,
        },
    )
}

fn render_session_surface(
    frame: &mut Frame<'_>,
    state: &TuiState,
    area: Rect,
    slots: &RenderSlots,
    theme: &Theme,
    truecolor: bool,
    surface: SessionSurface<'_>,
) -> RenderedComposer {
    let SessionSurface {
        snapshot,
        composer_key: key,
        interaction,
        transcript: transcript_view,
        tail,
        execution_line,
    } = surface;
    let padding = horizontal_padding(area.width);
    let normally_padded = horizontally_inset(area, padding);
    let content_column = session_content_area(area, state);
    let content_width = content_column.width;
    let content_detail = ResponsiveDetail::for_width(content_width);
    let header_detail = ResponsiveDetail::for_width(normally_padded.width);
    let show_header = area.height >= SESSION_HEADER_MINIMUM_HEIGHT;
    let session_id = snapshot.session.id;
    // A Subagent's Session is read rather than conversed with: the composer
    // stands down for a one-line way back, and Escape means leaving rather
    // than interrupting.
    let subagent_view = snapshot.session.is_subagent();
    let read_only = read_only_lines(state, content_width, theme).filter(|_| !subagent_view);
    let drawn_key = state.composer_key();
    let (text, composer_cursor, bindings) = state.composers().presentation(&drawn_key);
    let composer_text = text.as_ref();
    let attachments = state
        .composers()
        .attachment_rows(drawn_key.clone(), &state.attachment_previews);
    let desired_composer_height = if subagent_view {
        1
    } else if let Some(lines) = &read_only {
        u16::try_from(lines.len()).unwrap_or(u16::MAX)
    } else {
        composer_block_height(
            area.height,
            content_width,
            composer_text,
            composer_cursor,
            attachments.row_count(),
        )
    };
    // What stands here, and for which Session, is ComposerTop's to judge.
    let composer_top = slots.session_composer_top(&SessionComposerTopSlotContext {
        session_id,
        width: content_width,
        line: composer_top_parts(ComposerTop::of(snapshot, state.session_now()).line, theme),
    });
    let banner = access_banner(state, content_width, usize::from(area.height / 5), theme);
    let banner_height = u16::try_from(banner.lines.len()).unwrap_or(u16::MAX);
    // What stands above the composer, the banner the nearest to it.
    let above_height = composer_top.height().saturating_add(banner_height);
    let working_indicator = match &tail {
        SessionTail::Quiet | SessionTail::Refused(_) => RenderedSlot::empty(),
        SessionTail::Working {
            state: indicator_state,
            working_since,
            interrupt,
            watching,
            model,
            stilled_remote,
        } => {
            let context = WorkingIndicatorSlotContext {
                session_id,
                width: content_width,
                state: *indicator_state,
                working_since: *working_since,
                interrupt: *interrupt,
                watching: watching.clone(),
                current_model: model.as_ref().and_then(|(provider, model)| {
                    let DraftKey::Session(reference) = &key else {
                        return None;
                    };
                    let names = TranscriptModelNames {
                        catalog: state.model_picker.catalog_names(),
                        origin: &reference.origin,
                        revision: state.model_picker.catalog_revision(&reference.origin),
                    };
                    Some(model_display_name(Some(names), provider, model))
                }),
                stilled_remote: stilled_remote.clone(),
            };
            let default = working_indicator_line(
                &context,
                SessionTimestamp::now().0,
                binding_label(&CommandId::RequestInterrupt),
                state
                    .shimmer_clock
                    .frame(&context.state.label(), state.spinner_frame),
                theme,
                truecolor,
            );
            slots.working_indicator(&context, default)
        }
    };
    let mut working_indicator_lines = rendered_slot_lines(working_indicator, content_width, theme);
    if !working_indicator_lines.is_empty() {
        working_indicator_lines.insert(0, Line::default());
    }
    let usage = session_footer_metrics_text(snapshot, content_width)
        .map(|text| SlotText::new(text, theme.text.subdued));
    let agent = if let Some(error) = state.model.composer_notice() {
        vec![SlotText::new(
            session_footer_error(
                &error,
                &agent_selection_context(state, ResponsiveDetail::CoreOnly),
                usage.as_ref().map_or(usize::from(content_width), |usage| {
                    usize::from(content_width).saturating_sub(usage.text.width() + 2)
                }),
            ),
            theme.feedback.error,
        )]
    } else if snapshot.session.status == SessionStatus::Active && !content_detail.shows_secondary()
    {
        Vec::new()
    } else {
        agent_selection_readings(state, content_detail, theme.text.subdued)
    };
    let footer = slots.prompt_footer(
        &PromptFooterSlotContext {
            session_id,
            width: content_width,
        },
        &PromptContextSlotContext {
            session_id,
            agent,
            usage,
            update: update::indicator(state, theme),
        },
    );
    // The execution line the Landing drew stays drawn, one row above the footer
    // the Session view puts its Agent Selection in.
    let execution_height = u16::from(execution_line);
    let footer_height = footer.height().saturating_add(execution_height);
    let queued_prompts = state.queued_prompts(session_id);
    let desired_pending_height = if queued_prompts.is_empty() {
        0
    } else {
        (queued_prompts.len() as u16).min(3).saturating_add(2)
    };
    let core_height = u16::from(show_header)
        .saturating_add(desired_composer_height)
        .saturating_add(above_height)
        .saturating_add(footer_height)
        .saturating_add(TRANSCRIPT_BOTTOM_MARGIN)
        .saturating_add(1);
    let pending_room = area.height.saturating_sub(core_height);
    let pending_height = if pending_room >= 3 {
        desired_pending_height.min(pending_room)
    } else {
        0
    };
    let reserved_height = u16::from(show_header)
        .saturating_add(pending_height)
        .saturating_add(above_height)
        .saturating_add(footer_height)
        .saturating_add(TRANSCRIPT_BOTTOM_MARGIN)
        .saturating_add(1);
    let composer_height =
        desired_composer_height.min(area.height.saturating_sub(reserved_height).max(1));
    let transcript_rows = transcript_view.row_count_with_tail(&working_indicator_lines);
    let [_, transcript_without_latest, _, _, _, _, _, _] = session_areas(
        area,
        u16::from(show_header),
        pending_height,
        0,
        above_height,
        composer_height,
        footer_height,
    );
    let viewport_without_latest = transcript_viewport_height(transcript_without_latest);
    let [_, transcript_with_latest, _, _, _, _, _, _] = session_areas(
        area,
        u16::from(show_header),
        pending_height,
        1,
        above_height,
        composer_height,
        footer_height,
    );
    let viewport_with_latest = transcript_viewport_height(transcript_with_latest);
    let bottom_without_latest = transcript_rows.saturating_sub(viewport_without_latest);
    let (away_from_bottom, viewport_height, maximum_scroll, scroll_position) =
        if interaction.follow_latest.get() {
            (
                false,
                viewport_without_latest,
                bottom_without_latest,
                bottom_without_latest,
            )
        } else {
            let viewport_height = viewport_with_latest;
            let maximum_scroll = transcript_rows.saturating_sub(viewport_height);
            let scroll_position = interaction.anchor.get().map_or(maximum_scroll, |anchor| {
                transcript_view
                    .message_starts()
                    .iter()
                    .find(|start| start.message_id == anchor.message_id)
                    .map_or(maximum_scroll, |start| {
                        (start.row as isize)
                            .saturating_sub(anchor.screen_row)
                            .clamp(0, maximum_scroll as isize) as usize
                    })
            });
            // The Latest hint gives its row back as it goes, so the reader is
            // at the bottom once nothing is left below without it. Stopping a
            // row short would draw the hint over the very row it points to.
            if scroll_position >= bottom_without_latest {
                interaction.follow_latest.set(true);
                interaction.anchor.set(None);
                (
                    false,
                    viewport_without_latest,
                    bottom_without_latest,
                    bottom_without_latest,
                )
            } else {
                (true, viewport_height, maximum_scroll, scroll_position)
            }
        };
    let latest_height = u16::from(away_from_bottom);
    let [
        header_area,
        transcript_area,
        _transcript_margin,
        pending_area,
        latest_area,
        composer_top_area,
        composer_area,
        status_area,
    ] = session_areas(
        area,
        u16::from(show_header),
        pending_height,
        latest_height,
        above_height,
        composer_height,
        footer_height,
    );
    if show_header {
        render_session_header(
            frame,
            state,
            snapshot,
            horizontally_inset(header_area, padding),
            header_detail,
            theme,
        );
    }

    let transcript_area = in_column(transcript_area, content_column);
    let pending_area = in_column(pending_area, content_column);
    let latest_area = in_column(latest_area, content_column);
    let composer_top_area = in_column(composer_top_area, content_column);
    let composer_area = in_column(composer_area, content_column);
    let footer_area = in_column(status_area, content_column);
    let has_top_border = transcript_area.height > 1;
    // The top border pushes projected rows down one, so a pointer maps back to
    // a transcript row through the same offset the rows are drawn with.
    let border_rows = u16::from(has_top_border);
    let visible_rows = usize::from(transcript_area.height.saturating_sub(border_rows));
    let mut window =
        transcript_view.window_with_tail(&working_indicator_lines, scroll_position, visible_rows);
    spinner::overlay_frame(
        &mut window.rows,
        &window.spinner_rows,
        state.spinner_frame / 3,
    );
    let spinner_visible = window.spinner_rows.iter().any(|row| *row < visible_rows);
    let tail_start = transcript_view.row_count();
    let tail_is_stilled = matches!(
        &tail,
        SessionTail::Working {
            stilled_remote: Some(_),
            ..
        }
    );
    let tail_visible = !working_indicator_lines.is_empty()
        && !tail_is_stilled
        && scroll_position < transcript_rows
        && tail_start < scroll_position.saturating_add(viewport_height);
    state
        .session_animation_on_screen
        .set(spinner_visible || tail_visible);
    interaction.viewport.replace(Some(TranscriptViewport {
        height: viewport_height,
        scroll_position,
        maximum_scroll,
        message_starts: transcript_view.message_starts().to_vec(),
        unit_starts: transcript_view.unit_starts().to_vec(),
        diagram_toggles: transcript_view.diagram_toggles().to_vec(),
        content_top: transcript_area.y.saturating_add(border_rows),
        content_rows: transcript_area.height.saturating_sub(border_rows),
        content_left: transcript_area.x,
        content_width: transcript_area.width,
    }));
    if has_top_border {
        frame.render_widget(
            Block::default()
                .borders(Borders::TOP)
                .border_style(theme.border.subdued),
            transcript_area,
        );
    }
    // The rows come wrapped from the projection, so the draw places each one
    // on its own terminal row rather than handing them to a wrapping widget
    // (ADR 0020): the row a cell is drawn on is the row a pointer resolves.
    let content_top = transcript_area.y.saturating_add(border_rows);
    let buffer = frame.buffer_mut();
    for (index, row) in window.rows.iter().take(visible_rows).enumerate() {
        draw_row(
            buffer,
            transcript_area.x,
            content_top.saturating_add(u16::try_from(index).unwrap_or(u16::MAX)),
            transcript_area.width,
            row,
        );
    }
    // A strip's reserved rows were drawn blank with the rest; whether its
    // thumbnails go over them waits on what else the frame draws over them.
    let viewport = Rect::new(
        transcript_area.x,
        content_top,
        transcript_area.width,
        u16::try_from(visible_rows).unwrap_or(u16::MAX),
    );
    for strip in &window.strips {
        state.attachment_previews.want(&strip.strip);
        if strip.strip.draws_thumbnails() {
            state.attachment_previews.reserve(ReservedStrip {
                top: i32::from(content_top)
                    .saturating_add(i32::try_from(strip.top).unwrap_or(i32::MIN)),
                left: transcript_area.x.saturating_add(strip.left),
                width: strip.width,
                viewport,
                strip: strip.strip.clone(),
            });
        }
    }
    for visual in &window.visuals {
        state
            .visual_previews
            .want(&visual.visual_id, visual.columns, visual.rows);
        if visual.ready {
            state.visual_previews.reserve(ReservedVisual {
                top: i32::from(content_top)
                    .saturating_add(i32::try_from(visual.top).unwrap_or(i32::MIN)),
                left: transcript_area.x.saturating_add(visual.left),
                columns: visual.columns,
                rows: visual.rows,
                viewport,
                visual_id: visual.visual_id.clone(),
            });
        }
    }
    if let Some(selection) = state.text_selection.get()
        && selection.surface == super::selection::SelectionSurface::Transcript
        && !state.overlay_owns_input()
    {
        if selection.epoch == state.transcript_cache.selection_epoch() {
            transcript_view.highlight_selection(
                selection,
                buffer,
                Rect::new(
                    transcript_area.x,
                    content_top,
                    transcript_area.width,
                    transcript_area.height.saturating_sub(border_rows),
                ),
                scroll_position,
            );
        } else {
            state.text_selection.set(None);
        }
    }
    for link in &window.hyperlinks {
        let x = transcript_area
            .x
            .saturating_add(u16::try_from(link.column).unwrap_or(u16::MAX));
        let y = content_top.saturating_add(u16::try_from(link.row).unwrap_or(u16::MAX));
        let width = u16::try_from(link.width).unwrap_or(u16::MAX);
        if let Some(reference) = &link.reference {
            state
                .transcript_references
                .record(Rect::new(x, y, width, 1), reference.clone());
        }
        super::event_loop::frame_backend::register_hyperlink(buffer, x, y, width, &link.target);
    }
    // The refusal is drawn after the projected rows rather than among them: it
    // resembles Transcript content without ever becoming part of it.
    if let SessionTail::Refused(error) = &tail {
        let top = content_top
            .saturating_add(
                u16::try_from(transcript_view.row_count().saturating_sub(scroll_position))
                    .unwrap_or(u16::MAX),
            )
            .saturating_add(1);
        if top < transcript_area.bottom() {
            frame.render_widget(
                Paragraph::new(client_error_lines(error, theme)).wrap(Wrap { trim: false }),
                Rect::new(
                    transcript_area.x,
                    top,
                    transcript_area.width,
                    transcript_area.bottom().saturating_sub(top),
                ),
            );
        }
    }
    if pending_height > 0 {
        render_pending_prompts(
            frame,
            pending_area,
            state,
            &queued_prompts,
            content_detail,
            theme,
        );
    }
    if away_from_bottom {
        frame.render_widget(
            Paragraph::new(Line::styled(
                format!("Latest ↓ · {}", binding_label(&CommandId::FollowLatest)),
                theme.action.primary,
            ))
            .alignment(Alignment::Right),
            latest_area,
        );
    }
    let [composer_top_area, banner_area] =
        Layout::vertical([Constraint::Min(0), Constraint::Length(banner_height)])
            .areas(composer_top_area);
    render_slot(frame, composer_top_area, composer_top, theme);
    if let Some(step) = banner.step
        && banner_area.height > 0
    {
        record_readings(
            state,
            banner_area.bottom() - 1,
            banner_area.x,
            vec![(
                step,
                SemanticCommandId::ApprovalPostureLowerToCeiling.into(),
            )],
        );
    }
    frame.render_widget(Paragraph::new(banner.lines), banner_area);
    state.composer_top_drawn.set(Some(session_id));
    let cursor = if subagent_view {
        frame.render_widget(
            Paragraph::new(Line::styled(
                subagent_footer(state, snapshot),
                theme.text.subdued,
            )),
            composer_area,
        );
        None
    } else {
        draw_composer_place(
            frame,
            state,
            composer_area,
            ComposerContent {
                memory: state.composers(),
                key: drawn_key,
                text: composer_text,
                cursor: composer_cursor,
                bindings: &bindings,
                attachments: &attachments,
                previews: &state.attachment_previews,
            },
            read_only,
            theme,
        )
    };
    if execution_height > 0 && footer_area.height >= execution_height {
        frame.render_widget(
            Paragraph::new(execution_context(
                state,
                state.settings().appearance.show_icons,
                usize::from(footer_area.width),
            ))
            .style(theme.text.subdued),
            Rect::new(footer_area.x, footer_area.y, footer_area.width, 1),
        );
    }
    let presses = render_slot(
        frame,
        Rect::new(
            footer_area.x,
            footer_area.y.saturating_add(execution_height),
            footer_area.width,
            footer_area.height.saturating_sub(execution_height),
        ),
        footer,
        theme,
    );
    state.pointable_readings.borrow_mut().extend(presses);
    RenderedComposer {
        area: composer_area,
        cursor,
        banner: banner_height,
    }
}

/// Under width pressure the own Cost goes first, then the tree Cost, since
/// Context occupancy has priority over accumulated Cost.
fn session_footer_metrics_text(snapshot: &SessionSnapshot, width: u16) -> Option<String> {
    let tree = snapshot
        .total_usage()
        .and_then(|total| {
            total.cost.map(|cost| CostTotal {
                cost,
                is_partial: total.cost_is_partial,
            })
        })
        .and_then(footer_cost);
    let own = snapshot.own_cost.and_then(footer_cost);
    // The own Cost stands before the tree Cost only where descendants moved
    // the figure, so a Session with none never repeats itself in brackets.
    let costs = match (own, &tree) {
        (Some(own), Some(tree)) if own != *tree => vec![format!("{own} ({tree})"), tree.clone()],
        _ => tree.into_iter().collect(),
    };
    let (full, minimal) = match snapshot.session.context_fill {
        Some(fill) => {
            let count = compact_count(fill.occupied_tokens);
            match fill.capacity_tokens.filter(|capacity| *capacity > 0) {
                Some(capacity) => {
                    // Integer arithmetic rounds halves up without losing large
                    // counts to floating-point precision or capping the result.
                    let rounded = (u128::from(fill.occupied_tokens) * 100
                        + u128::from(capacity) / 2)
                        / u128::from(capacity);
                    let percent = format!("{rounded}%");
                    (Some(format!("{count} ({percent})")), Some(percent))
                }
                None => (Some(count.clone()), Some(count)),
            }
        }
        None => (None, None),
    };
    let combined = costs
        .into_iter()
        .map(|cost| match &full {
            Some(fill) => format!("{fill} · {cost}"),
            None => cost,
        })
        .collect::<Vec<_>>();
    combined
        .into_iter()
        .chain([full, minimal].into_iter().flatten())
        .find(|text| UnicodeWidthStr::width(text.as_str()) <= usize::from(width))
}

/// What the line above a Session's composer opens with where the Agent
/// Selection standing is not the one its Prompt Cache was written under. It
/// names no change of the user's, since a Provider's fallback is none.
const SELECTION_CHANGED: &str = "Prompt cache does not cover this selection";

/// What the line above a Session's composer says, part by part. In the
/// final stretch before the Prompt Cache lapses, a dim countdown; in the two
/// minutes before a pending scheduled Compaction falls due, a dim countdown
/// to that in its place, saying nothing of why. Once the cache has lapsed,
/// in the warning colour, that it lapsed, what the next Prompt costs beyond
/// what it would have warm — or that it re-reads the whole context,
/// where that cannot be priced. While it is warm under
/// a Selection it was not written under, in the warning colour, that it does
/// not cover it and what the next Prompt costs for that, shaped as the cold
/// line is. It is a line about the Session rather than a Notice: no
/// interaction dismisses it, and it stands for as long as it is true, until
/// the next Turn has written the cache afresh.
fn composer_top_parts(line: Option<ComposerTopLine>, theme: &Theme) -> Vec<SlotText> {
    let warning = |parts: Vec<String>| {
        parts
            .into_iter()
            .map(|part| SlotText::new(part, theme.feedback.warning))
            .collect()
    };
    match line {
        None => Vec::new(),
        Some(ComposerTopLine::LapsesIn { seconds }) => vec![SlotText::new(
            format!("Prompt cache lapses in {}", countdown(seconds)),
            theme.text.subdued,
        )],
        Some(ComposerTopLine::Lapsed { penalty }) => warning(vec![
            "Prompt cache lapsed".to_owned(),
            cold_prompt_cost(penalty),
        ]),
        Some(ComposerTopLine::SelectionChanged { penalty }) => warning(vec![
            SELECTION_CHANGED.to_owned(),
            cold_prompt_cost(penalty),
        ]),
        Some(ComposerTopLine::CompactingIn { seconds }) => vec![SlotText::new(
            format!("Compacting in {}", countdown(seconds)),
            theme.text.subdued,
        )],
    }
}

/// What the next Prompt pays for reading the context cold, as the line above
/// the composer says it: `penalty` more than it would warm, or, where that
/// cannot be priced, that it re-reads the whole context.
fn cold_prompt_cost(penalty: Option<LapsePenalty>) -> String {
    shaman_client_model::context::cold_prompt_cost(penalty)
}

/// One Cost figure as the footer states it: a known zero only where more may
/// yet accrue, and unknown Cost never.
fn footer_cost(total: CostTotal) -> Option<String> {
    shaman_client_model::context::displayable_cost(total)
}

fn working_indicator_line(
    context: &WorkingIndicatorSlotContext,
    now: u64,
    interrupt_binding: &str,
    animation_frame: usize,
    theme: &Theme,
    truecolor: bool,
) -> Line<'static> {
    let label = context.label();
    // A Provisional Session carries no elapsed time: only the Server knows when
    // Working began, and it has not said so yet. A stilled indicator carries
    // none either. The guidance stands either way when offered, so elapsed time
    // is a prefix to it rather than a case of its own.
    let elapsed = context
        .working_since
        .map(|since| working_elapsed(since, SessionTimestamp(now)));
    // Interrupting a Monitoring Session stops its Watches and nothing else,
    // so the gesture is offered as stopping them.
    let stops_watches = context.state.stops_watches();
    let guidance = context.interrupt.map(|interrupt| {
        shaman_client_model::keys::interrupt_guidance(interrupt, stops_watches, interrupt_binding)
    });
    let metadata = match (elapsed, guidance) {
        (None, None) => String::new(),
        (Some(said), None) | (None, Some(said)) => format!(" ({said})"),
        (Some(elapsed), Some(guidance)) => format!(" ({elapsed} • {guidance})"),
    };
    // Only the live label shimmers; what it names stays readable beside it.
    // While stilled, `context.label()` already weaves `watching` before
    // `"when <remote> last answered"`, so do not repeat it after the label.
    let watching = if context.stilled_remote.is_some() {
        None
    } else {
        context
            .watching
            .as_ref()
            .map(|watching| SlotText::new(format!(" {watching}"), theme.text.subdued))
    };
    let model = context.current_model.as_ref().and_then(|model| {
        let text = format!(" · {model}");
        let watching_width = watching
            .as_ref()
            .map_or(0, |watching| watching.text.width());
        (label.width() + watching_width + text.width() + metadata.width()
            <= usize::from(context.width))
        .then(|| SlotText::new(text, theme.text.subdued))
    });
    let label_spans: Vec<SlotText> = if context.stilled_remote.is_some() {
        vec![SlotText::new(label.into_owned(), theme.text.subdued)]
    } else {
        shimmered_label_spans(
            &label,
            animation_frame,
            theme.text.primary,
            theme.text.subdued,
            truecolor,
        )
        .into_iter()
        .map(|span| SlotText::new(span.content.into_owned(), span.style))
        .collect()
    };
    Line::from(
        truncate_slot_text(
            label_spans
                .into_iter()
                .chain(watching)
                .chain(model)
                .chain(std::iter::once(SlotText::new(metadata, theme.text.subdued)))
                .collect(),
            usize::from(context.width),
        )
        .into_iter()
        .map(|item| Span::styled(item.text, item.style))
        .collect::<Vec<_>>(),
    )
}

pub(super) fn shimmered_label_spans(
    label: &str,
    animation_frame: usize,
    primary: Style,
    subdued: Style,
    truecolor: bool,
) -> Vec<Span<'static>> {
    label
        .graphemes(true)
        .zip(shimmer::styles(
            label,
            animation_frame,
            primary,
            subdued,
            truecolor,
        ))
        .map(|(character, style)| Span::styled(character.to_string(), style))
        .collect()
}

/// The open Session's header, as the model reads it ([`SessionHeader`]), laid
/// out across the head of the main view.
fn render_session_header(
    frame: &mut Frame<'_>,
    state: &TuiState,
    snapshot: &SessionSnapshot,
    area: Rect,
    detail: ResponsiveDetail,
    theme: &Theme,
) {
    // The open Session's, or the one a Provisional Session claims, which the
    // Landing's Server would make.
    let origin = state
        .model
        .open()
        .reference()
        .map_or(state.model.landing_origin(), |reference| &reference.origin);
    let header = state.model.header_of(origin, snapshot);
    let show_icons = state.settings().appearance.show_icons;
    let width = usize::from(area.width);
    let orientation = header_orientation_readings(state, &header, detail, show_icons);
    let title = if header.title_pending {
        shaman_client_model::header::INITIALISING_TITLE
    } else {
        header.title.as_str()
    };
    // The Icon leads the Title as a span of its own, apart from the Title
    // text, so a pointer press can later target it on its own (issue #360).
    // The model offers it only beside a Title that has something to stand
    // beside: an empty Title leaves the center blank, Icon included.
    let icon_prefix = header
        .icon
        .filter(|_| show_icons && !header.title_pending)
        .map(|icon| format!("{icon} "));
    // A Subagent's Title and Icon are no one's to choose, so neither is a
    // way into renaming it or choosing its Icon.
    let pressable = !snapshot.session.is_subagent();
    let icon_width = icon_prefix.as_deref().map(str::width).unwrap_or(0);
    // Each side may always hold a third of the header, and whatever more a
    // centered Title leaves it, so a short Title stays centered however long
    // the branch beside it runs.
    let centered_side = (width.saturating_sub(icon_width + title.width()) / 2)
        .saturating_sub(SESSION_HEADER_TITLE_GAP);
    let side_width = (width / 3).max(centered_side);
    let (orientation, orientation_presses) = fit_execution_readings(orientation, side_width);
    record_readings(state, area.y, area.x, orientation_presses);
    // What the Session links and what its branch wants done stand at the
    // right, the branch its Worktree stands on beside them, giving way to
    // them: the model names none where there is no branch to name.
    let pieces = pull_requests::header_pieces(state, width, theme);
    let pieces_width: usize = pieces.iter().map(|piece| piece.text.width()).sum();
    // All of it shares the room the side had for the branch alone, so the
    // Title stands where it did; but a branch worth telling from another is
    // kept where half the header holds both.
    let branch_room = if pieces_width == 0 {
        side_width
    } else {
        let held = pieces_width + HEADER_PIECES_GAP;
        side_width
            .saturating_sub(held)
            .max((width / 2).saturating_sub(held).min(HEADER_BRANCH_KEPT))
    };
    let branch = header
        .checkout
        .filter(|_| {
            detail.shows_secondary() && (pieces_width == 0 || branch_room >= HEADER_BRANCH_LEAST)
        })
        .map(|reading| reading.context_cut_to(show_icons, branch_room))
        .unwrap_or_default();
    let pieces_gap = if branch.is_empty() || pieces_width == 0 {
        0
    } else {
        HEADER_PIECES_GAP
    };
    let right_width = branch.width() + pieces_gap + pieces_width;
    // The Title has all the sides leave it, and gives up the center before it
    // gives up any of its text.
    let side_reach = |drawn_width: usize| match drawn_width {
        0 => 0,
        drawn_width => drawn_width + SESSION_HEADER_TITLE_GAP,
    };
    let title_start = side_reach(orientation.width());
    let title_room = width.saturating_sub(title_start + side_reach(right_width));
    let title = truncate_to_width(title, title_room.saturating_sub(icon_width));
    let mut column = width.saturating_sub(right_width).max(orientation.width());
    let spacing = " ".repeat(column - orientation.width());
    let mut spans = vec![
        Span::styled(orientation, theme.text.subdued),
        Span::raw(spacing),
    ];
    let mut presses = Vec::new();
    if !branch.is_empty() {
        let columns = column..column + branch.width();
        // A Session a Server has made is in a Repository to check a pull
        // request out of.
        if state.model.open().projection().is_some() {
            presses.push((
                columns.clone(),
                SemanticCommandId::PullRequestCheckout.into(),
            ));
        }
        column = columns.end + pieces_gap;
        spans.push(Span::styled(branch, theme.text.subdued));
        spans.push(Span::raw(" ".repeat(pieces_gap)));
    }
    for piece in pieces {
        let columns = column..column + piece.text.width();
        if let Some(press) = piece.press {
            presses.push((columns.clone(), press.into()));
        }
        column = columns.end;
        spans.push(Span::styled(piece.text, piece.style));
    }
    record_readings(state, area.y, area.x, presses);
    frame.render_widget(Paragraph::new(rows::cleaned(&Line::from(spans))), area);
    if !title.is_empty() {
        let drawn_width = icon_width + title.width();
        let title_offset = (width.saturating_sub(drawn_width) / 2).clamp(
            title_start,
            title_start + title_room.saturating_sub(drawn_width),
        );
        let title_area = Rect::new(
            area.x + title_offset as u16,
            area.y,
            drawn_width as u16,
            area.height,
        );
        let mut spans = Vec::new();
        if let Some(icon_prefix) = icon_prefix {
            // Recorded here rather than resolved from the Title's own
            // geometry, because the Icon is the target: a press meant for
            // the Title text beside it opens nothing (issue #360).
            if pressable {
                *state.header_icon_area.borrow_mut() = Some(PointableSpan::new(
                    title_area.y,
                    title_area.x..title_area.x.saturating_add(icon_width as u16),
                ));
            }
            spans.push(Span::styled(icon_prefix, theme.text.primary));
        }
        // The Title text is the way into renaming the open Session (once its Title has settled).
        if !header.title_pending && pressable {
            let title_x = title_area.x.saturating_add(icon_width as u16);
            *state.header_title_area.borrow_mut() = Some(PointableSpan::new(
                title_area.y,
                title_x..title_x.saturating_add(title.width() as u16),
            ));
        }
        let title_style = if header.title_pending {
            theme.text.subdued
        } else {
            theme.text.primary
        };
        spans.push(Span::styled(title, title_style));
        frame.render_widget(Paragraph::new(Line::from(spans)), title_area);
    }
}

/// The one line that stands in the composer's place while a Subagent's
/// Session is open: that it is a Subagent's — and, for a peer-owned one opened
/// apart from its parent's tree, whose — how many Delegations wait queued
/// behind its work, where any do, and what Escape does there. Escape leaves
/// for the parent, unless all that is left in the Session is its Watches,
/// which Escape there stops instead; with no parent this Client reaches it
/// does nothing else, and the line says nothing of it.
fn subagent_footer(state: &TuiState, snapshot: &SessionSnapshot) -> String {
    let mut footer = String::from("Subagent session");
    let parent = state.model.open_subagent_parent();
    if let Some(peer) = state.model.subagent_from_peer() {
        footer.push_str(" from ");
        footer.push_str(peer);
    }
    // What it inherited, and whether a limit lowered it: read, never chosen.
    if let Some(posture) = state.model.subagent_bar().and_then(|bar| bar.posture) {
        footer.push_str(" · ");
        footer.push_str(&posture);
    }
    if let Some(queued) = queued_words(snapshot.queued_delegations) {
        footer.push_str(" · ");
        footer.push_str(&queued);
    }
    if snapshot.working_since().is_none() && snapshot.monitoring_since().is_some() {
        footer.push_str(" · Esc stops its watches");
    } else if parent.is_some() {
        footer.push_str(" · Esc returns to the parent");
    }
    footer
}

/// Where a Session header says the Session is, reading by reading: its Remote,
/// when it lives on one, and its Workspace, where the header has room
/// for it. The Remote's name is a way into `/connect`, and each Icon, where
/// Icons are drawn, into the Icon Picker over what it stands for. The
/// Workspace's name and the separator are not choices.
fn header_orientation_readings(
    state: &TuiState,
    header: &SessionHeader<'_>,
    detail: ResponsiveDetail,
    show_icons: bool,
) -> Vec<ExecutionReading> {
    let mut readings = Vec::new();
    if let Some(remote) = header.remote.as_deref() {
        if show_icons {
            readings.push(ExecutionReading::pressable(
                format!("{} ", remote_glyph(state, remote)),
                // The Remote the open Session lives on, which a Subagent opened
                // inside a tree spanning Servers does apart from the Landing.
                SemanticCommandId::RemoteIconChoose.on_origin(
                    state
                        .model
                        .open()
                        .reference()
                        .map_or(state.model.landing_origin(), |reference| &reference.origin)
                        .clone(),
                ),
            ));
        }
        readings.push(ExecutionReading::pressable(
            remote,
            SemanticCommandId::ConnectOpen,
        ));
        // The open Session's Remote, once its loss is the reader's to see, is
        // marked unreachable beside its name, as its Sidebar row is: a remote
        // Subagent open beside the Landing says so here, the Landing's own
        // Server staying live.
        if state
            .model
            .unreachable_remote()
            .is_some_and(|unreachable| unreachable.name == remote)
        {
            readings.push(ExecutionReading::inert(" [unreachable]"));
        } else if let Some(tag) = state.model.access_in_view().tag() {
            readings.push(ExecutionReading::inert(format!(" [{tag}]")));
        }
    }
    if detail.shows_secondary() {
        if !readings.is_empty() {
            readings.push(ExecutionReading::inert(" · "));
        }
        if show_icons {
            let icon = format!("{} ", header.workspace_icon);
            // A Session a Server has made offers its Workspace's Icon to
            // choose; a claim's names one it has not yet been answered about.
            readings.push(match state.model.open().reference() {
                Some(reference) => ExecutionReading::pressable(
                    icon,
                    SemanticCommandId::WorkspaceIconChoose
                        .on_workspace(reference.origin.clone(), header.workspace.id.clone()),
                ),
                None => ExecutionReading::inert(icon),
            });
        }
        readings.push(ExecutionReading::inert(header.workspace_name.clone()));
    }
    readings
}

fn agent_selection_context(state: &TuiState, detail: ResponsiveDetail) -> String {
    agent_selection_readings(state, detail, Style::default())
        .into_iter()
        .map(|reading| reading.text)
        .collect()
}

/// The Agent Selection as [`agent_selection_context`] says it, reading by
/// reading in `style`: the Provider and the Model are ways into `/models`,
/// and each Model Option chosen — the reasoning effort, the Context, and the
/// rest — into `/options`. The separators are not choices.
fn agent_selection_readings(
    state: &TuiState,
    detail: ResponsiveDetail,
    style: Style,
) -> Vec<SlotText> {
    let selection = match state.model.agent_in_view() {
        AgentInView::Selected(selection) => selection,
        AgentInView::Unavailable => return vec![SlotText::new(AGENT_UNAVAILABLE, style)],
        AgentInView::NotKnown => return Vec::new(),
    };
    let detailed = detail.shows_secondary();
    let show_icons = state.settings().appearance.show_icons;
    let mut readings = Vec::new();
    let origin = state.model.open_origin();
    for reading in state
        .model_picker
        .selection_readings_on(origin, &selection, detailed)
    {
        if !readings.is_empty() {
            readings.push(SlotText::new(" · ", style));
        }
        let (text, press) = match reading.part {
            // The Provider's glyph leads the detailed summary, as part of the
            // Provider it stands for.
            SelectionPart::Provider => (
                glyph_label(
                    show_icons,
                    state.model.composer_agent_reading().provider_glyph,
                    &reading.text,
                ),
                SemanticCommandId::ModelList,
            ),
            SelectionPart::Model => (reading.text, SemanticCommandId::ModelList),
            SelectionPart::Option => (reading.text, SemanticCommandId::ModelOptions),
        };
        readings.push(SlotText::new(text, style).pressing(Some(press.into())));
    }
    readings
}

/// The columns a Session's content is drawn in: the frame's own padding, then
/// the Session Content Width the reader has chosen. The Session view and the
/// shell one opens into read it the same way, so a composer keeps its columns
/// across hydration as well as its row.
fn session_content_area(area: Rect, state: &TuiState) -> Rect {
    session_content_column(
        horizontally_inset(area, horizontal_padding(area.width)),
        state.settings().session.content_width,
    )
}

fn session_areas(
    area: Rect,
    header_height: u16,
    pending_height: u16,
    latest_height: u16,
    composer_top_height: u16,
    composer_height: u16,
    footer_height: u16,
) -> [Rect; 8] {
    Layout::vertical([
        Constraint::Length(header_height),
        Constraint::Min(1),
        // The Transcript's bottom margin. Vertical rhythm inside the
        // Transcript separates its own entries; this row keeps the last of
        // them off the composer below, and is layout's to draw rather than a
        // trailing blank the projection pads itself with.
        Constraint::Length(TRANSCRIPT_BOTTOM_MARGIN),
        Constraint::Length(pending_height),
        Constraint::Length(latest_height),
        Constraint::Length(composer_top_height),
        Constraint::Length(composer_height),
        Constraint::Length(footer_height),
    ])
    .areas(area)
}

fn transcript_viewport_height(area: Rect) -> usize {
    usize::from(if area.height > 1 {
        area.height.saturating_sub(1)
    } else {
        area.height
    })
}

struct ComposerContent<'a> {
    memory: Composers<'a>,
    key: DraftKey,
    text: &'a str,
    cursor: usize,
    bindings: &'a ComposerBindings,
    /// How the Attachments the draft binds present: one line each beneath its
    /// text, or a strip of thumbnails above it.
    attachments: &'a AttachmentRows,
    previews: &'a AttachmentPreviews,
}

fn render_composer(
    frame: &mut Frame<'_>,
    area: Rect,
    content: ComposerContent<'_>,
    style: Style,
    theme: &Theme,
) -> Position {
    let ComposerContent {
        memory,
        key,
        text,
        cursor,
        bindings,
        attachments,
        previews,
    } = content;
    let block = Block::default()
        .borders(Borders::ALL)
        .padding(Padding::horizontal(COMPOSER_TEXT_MARGIN))
        .border_style(style);
    let content_area = block.inner(area);
    let content_width = composer_content_width(area.width);
    // The Attachments stand still beside the text as it scrolls — their
    // lines beneath it, or their strip above it — and give way before the
    // text's last row does.
    let attachment_rows = u16::try_from(attachments.row_count())
        .unwrap_or(u16::MAX)
        .min(content_area.height.saturating_sub(1));
    let (text_area, attachment_area) = match attachments {
        AttachmentRows::Lines(_) => {
            let text_area = Rect {
                height: content_area.height.saturating_sub(attachment_rows),
                ..content_area
            };
            let attachment_area = Rect {
                y: text_area.bottom(),
                height: attachment_rows,
                ..content_area
            };
            (text_area, attachment_area)
        }
        AttachmentRows::Strip(_) => {
            let attachment_area = Rect {
                height: attachment_rows,
                ..content_area
            };
            let text_area = Rect {
                y: attachment_area.bottom(),
                height: content_area.height.saturating_sub(attachment_rows),
                ..content_area
            };
            (text_area, attachment_area)
        }
    };
    let content_height = area
        .height
        .saturating_sub(2)
        .saturating_sub(attachment_rows)
        .max(1);
    let layout = TextLayout::new(text, content_width);
    let (cursor_row, cursor_column) =
        layout.cursor_position_with_affinity(cursor, memory.prefers_previous_row(key.clone()));
    let scroll = cursor_row.saturating_sub(content_height.saturating_sub(1));
    memory.record_frame(key, text_area, scroll);
    let (paragraph, text_style) = if text.is_empty() {
        (
            Paragraph::new(Span::styled(
                "Type a prompt, run a /command, use a $skill",
                theme.form_field.placeholder,
            )),
            Style::default(),
        )
    } else {
        (
            Paragraph::new(wrapped_composer_lines(&layout, bindings, theme)),
            theme.form_field.text,
        )
    };
    frame.render_widget(
        Paragraph::new(Text::default())
            .style(text_style)
            .block(block),
        area,
    );
    frame.render_widget(paragraph.style(text_style).scroll((scroll, 0)), text_area);
    let lines = match attachments {
        AttachmentRows::Lines(lines) => {
            lines.iter().map(|line| Line::from(line.as_str())).collect()
        }
        AttachmentRows::Strip(strip) => {
            previews.want(strip);
            if strip.draws_thumbnails() {
                previews.reserve(ReservedStrip {
                    top: i32::from(attachment_area.y),
                    left: attachment_area.x,
                    width: attachment_area.width,
                    viewport: attachment_area,
                    strip: strip.clone(),
                });
                Vec::new()
            } else {
                strip.lines().map(Line::from).collect()
            }
        }
    };
    frame.render_widget(
        Paragraph::new(lines).style(theme.text.subdued),
        attachment_area,
    );
    Position::new(
        area.x
            .saturating_add(1)
            .saturating_add(COMPOSER_TEXT_MARGIN)
            .saturating_add(cursor_column),
        text_area
            .y
            .saturating_add(cursor_row.saturating_sub(scroll)),
    )
}

fn render_pending_prompts(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &TuiState,
    prompts: &[QueuedPrompt<'_>],
    detail: ResponsiveDetail,
    theme: &Theme,
) {
    let queue = binding_label(&CommandId::InvokeSemantic(
        SemanticCommandId::QueuedPromptsOpen,
    ));
    let managing = matches!(
        state.model.composer_mode(),
        ComposerMode::QueuedPrompts { .. }
    );
    let steers = state.model.open_session_steers() && state.model.open_above_ceiling().is_none();
    let title = if !detail.shows_secondary() || !state.model.access_in_view().operates() {
        // What its Server lets this side only read, it offers nothing of.
        " Pending ".to_owned()
    } else if managing && !steers {
        // A Provider taking no steer is offered none, its Prompts waiting for
        // the Turn at work to end, nor is a Session past this side's limit.
        format!(
            " Pending · {} cancel ",
            binding_label(&CommandId::CancelSelectedPrompt)
        )
    } else if managing {
        format!(
            " Pending · {} steer · {} cancel ",
            binding_label(&CommandId::PromoteSelectedPrompt),
            binding_label(&CommandId::CancelSelectedPrompt)
        )
    } else {
        format!(" Pending · {queue} manage ")
    };
    let selected = match state.model.composer_mode() {
        ComposerMode::QueuedPrompts { selected } => Some(selected),
        _ => None,
    };
    let visible_rows = usize::from(area.height.saturating_sub(2));
    let lines = prompts
        .iter()
        .enumerate()
        .map(|(index, prompt)| {
            // A steer its Provider refused leads the box, saying so, where it
            // waits for the turn to end and may be taken back (ADR 0087).
            let text = if prompt.refused {
                format!("Refused · {}", prompt.text.replace('\n', " "))
            } else {
                prompt.text.replace('\n', " ")
            };
            let marker = if selected == Some(prompt.id) {
                "› "
            } else {
                "  "
            };
            let style = if selected == Some(prompt.id) {
                theme.selection.focused
            } else {
                theme.text.subdued
            };
            // A Prompt a Sidekick sent leads with the Sidekick's name, which is
            // the way into its Session while that Session may be opened; one a
            // Sidekick on a Peer sent leads with that Peer's name, and nowhere.
            let (name, sidekick) = match &prompt.author {
                None => return Line::styled(format!("{marker}{text}"), style),
                Some(Author::Sidekick { session_id, title }) => {
                    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
                    let name = if title.is_empty() {
                        "A sidekick".to_owned()
                    } else {
                        format!("Sidekick · {title}")
                    };
                    (name, Some(*session_id))
                }
                Some(Author::PeerSidekick { peer, .. }) => (
                    format!(
                        "A sidekick on {}",
                        peer.split_whitespace().collect::<Vec<_>>().join(" ")
                    ),
                    None,
                ),
                Some(Author::Unknown) => return Line::styled(format!("{marker}{text}"), style),
            };
            let start = area
                .x
                .saturating_add(1)
                .saturating_add(marker.width() as u16);
            let end = start
                .saturating_add(name.width() as u16)
                .min(area.right().saturating_sub(1));
            if let Some(session_id) = sidekick
                && index < visible_rows
                && start < end
                && state.led_session_reachable(session_id)
            {
                state.queued_sidekick_names.borrow_mut().push((
                    PointableSpan::new(area.y + 1 + index as u16, start..end),
                    session_id,
                ));
            }
            Line::from(vec![
                Span::styled(marker, style),
                Span::styled(name, style.add_modifier(Modifier::BOLD)),
                Span::styled(format!(": {text}"), style),
            ])
        })
        .collect::<Vec<_>>();
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .borders(Borders::ALL)
                .title(title)
                .title_style(theme.border.title)
                .border_style(if managing {
                    theme.border.default
                } else {
                    theme.border.subdued
                }),
        ),
        area,
    );
}

/// How long until the next attempt, in the whole seconds a reader counts down.
fn retry_countdown(retry_in: std::time::Duration) -> String {
    let seconds = retry_in.as_secs() + u64::from(retry_in.subsec_millis() > 0);
    format!("{seconds}s")
}

/// `seconds` as a countdown above the composer reads it, `M:SS`, the minutes
/// unbounded.
fn countdown(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The one line a Remote that has stopped answering is drawn on: directly
/// above the composer, on the Session View and the Landing alike. It names the
/// Remote — never "Shaman", because the rest of the Client is working — the
/// schedule its recovery is on, and the retry the reader may ask for
/// themselves. Where the Remote cannot be reached for a reason the reader can
/// act on, that is said in full on the rows above it, as many as it wraps to.
/// Answers the rows it took, so whatever else stands above the composer
/// stands above it in turn.
fn render_unreachable_banner(
    frame: &mut Frame<'_>,
    state: &TuiState,
    composer: Rect,
    theme: &Theme,
) -> u16 {
    if composer.y <= frame.area().y || composer.width == 0 {
        return 0;
    }
    let Some((remote, status)) = state.unreachable_remote() else {
        let origin = state.model.open_origin();
        let phase = state.model.connection().interruption_phase(origin);
        let label = match phase {
            shaman_protocol::InterruptionPhase::Reconnecting => {
                let text = phase.banner_label().unwrap_or("Reconnecting");
                origin.remote_name().map(|name| format!("{name} · {text}…"))
            }
            shaman_protocol::InterruptionPhase::RefreshingSession => {
                phase.banner_label().map(|text| format!("{text}…"))
            }
            shaman_protocol::InterruptionPhase::Connected
            | shaman_protocol::InterruptionPhase::SilentStale
            | shaman_protocol::InterruptionPhase::Unreachable => None,
        };
        let Some(label) = label else {
            return 0;
        };
        let row = composer.y.saturating_sub(1);
        state
            .attachment_previews
            .cover(Rect::new(composer.x, row, composer.width, 1));
        frame.render_widget(
            Paragraph::new(Line::styled(
                pad_to_width(&label, usize::from(composer.width)),
                theme.text.subdued,
            )),
            Rect::new(composer.x, row, composer.width, 1),
        );
        return 1;
    };
    let row = composer.y.saturating_sub(1);
    state
        .attachment_previews
        .cover(Rect::new(composer.x, row, composer.width, 1));
    let lead = format!(
        "{remote} is unreachable · retrying in {} (attempt {}) · ",
        retry_countdown(status.retry_in),
        status.attempt
    );
    // The affordance reads what a press on it does, and is the whole of what
    // that press has to land within: a login, where one is needed.
    let reason = state.unreachable_reason(state.model.open_origin());
    let action = state.recovery_action(state.model.open_origin());
    let offer = action.label();
    // Keep the whole action clickable even when the countdown won't fit.
    let room = usize::from(composer.width).saturating_sub(offer.width());
    let lead = if lead.width() <= room {
        lead
    } else {
        truncate_to_width(&format!("{remote} is unreachable · "), room)
    };
    // It, and why above it, stand over whatever the Transcript drew there,
    // so each is painted the whole way across.
    let rest = usize::from(composer.width).saturating_sub(lead.width() + offer.width());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(lead.clone(), theme.feedback.warning),
            Span::styled(
                offer,
                theme.accent.primary.add_modifier(Modifier::UNDERLINED),
            ),
            Span::raw(" ".repeat(rest)),
        ])),
        Rect::new(composer.x, row, composer.width, 1),
    );
    let start = composer.x.saturating_add(lead.width() as u16);
    let end = start.saturating_add(offer.width() as u16);
    if end <= composer.x.saturating_add(composer.width) {
        *state.unreachable_banner_area.borrow_mut() = Some(PointableSpan::new(row, start..end));
    }
    let why = match action {
        shaman_client_model::relays::RecoveryAction::PairAgain => {
            format!("Pairing ended. Use a fresh invite from {remote} with /pair.")
        }
        shaman_client_model::relays::RecoveryAction::Details {
            summary,
            explanation,
        } => format!("{summary}. {explanation}"),
        _ => match reason {
            Some(reason) => unreachable_reason::in_full(reason),
            None => return 1,
        },
    };
    let why = TextLayout::new(&why, composer.width)
        .rows()
        .map(|row| row.text.to_owned())
        .collect::<Vec<_>>();
    let room = usize::from(row.saturating_sub(frame.area().y));
    let why = &why[..why.len().min(room)];
    let top = row.saturating_sub(why.len() as u16);
    let area = Rect::new(composer.x, top, composer.width, why.len() as u16);
    state.attachment_previews.cover(area);
    frame.render_widget(
        Paragraph::new(
            why.iter()
                .map(|line| {
                    Line::styled(
                        pad_to_width(line, usize::from(composer.width)),
                        theme.feedback.warning,
                    )
                })
                .collect::<Vec<_>>(),
        ),
        area,
    );
    1 + why.len() as u16
}

fn render_reconnect_overlay(frame: &mut Frame<'_>, theme: &Theme) {
    frame.render_widget(Block::default().style(theme.surface.overlay), frame.area());
    let area = centered_rect(frame.area(), 48, 5);
    frame.render_widget(Clear, area);
    let details = if area.width >= 42 {
        vec![
            Line::styled("Reconnecting to Shaman…", theme.feedback.warning),
            Line::default(),
            Line::styled("Your session will resume automatically", theme.text.subdued),
        ]
    } else {
        vec![
            Line::styled("Reconnecting to Shaman…", theme.feedback.warning),
            Line::styled("Your session will", theme.text.subdued),
            Line::styled("resume automatically", theme.text.subdued),
        ]
    };
    frame.render_widget(
        Paragraph::new(Text::from(details))
            .alignment(Alignment::Center)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme.border.default)
                    .style(theme.surface.elevated),
            ),
        area,
    );
}

/// The rows a composer block asks for: its text's rows up to a third of the
/// terminal, the rows its Attachments take beside them, and its two borders.
fn composer_block_height(
    terminal_height: u16,
    width: u16,
    text: &str,
    cursor: usize,
    attachment_lines: usize,
) -> u16 {
    let layout = TextLayout::new(text, composer_content_width(width));
    let cursor_rows = layout.cursor_position(cursor).0.saturating_add(1);
    let desired = layout.row_count().max(cursor_rows).max(1);
    let cap = (terminal_height / 3).max(1);
    desired
        .min(cap)
        .saturating_add(u16::try_from(attachment_lines).unwrap_or(u16::MAX))
        .saturating_add(2)
}

/// The columns a Prompt's text is laid out over inside a composer block of
/// `width`: its two borders, less the margin that keeps typed text off them.
fn composer_content_width(width: u16) -> u16 {
    width
        .saturating_sub(2)
        .saturating_sub(COMPOSER_TEXT_MARGIN.saturating_mul(2))
        .max(1)
}

fn wrapped_composer_lines(
    layout: &TextLayout<'_>,
    bindings: &ComposerBindings,
    theme: &Theme,
) -> Text<'static> {
    let lines = layout
        .rows()
        .map(|row| {
            let mut line = Vec::<(Style, String)>::new();
            for (offset, character) in row.text.char_indices() {
                let Some(character) = drawn_character(character) else {
                    continue;
                };
                let offset = row.start + offset;
                let style = if bindings.invalid.iter().any(|range| range.contains(&offset)) {
                    theme.feedback.error
                } else if let Some(binding) = bindings
                    .bound
                    .iter()
                    .find(|binding| binding.span.contains(&offset))
                {
                    binding.kind.style(theme)
                } else {
                    theme.form_field.text
                };
                match line.last_mut() {
                    Some((current, text)) if *current == style => text.push(character),
                    _ => line.push((style, character.to_string())),
                }
            }
            styled_composer_line(line)
        })
        .collect::<Vec<_>>();
    Text::from(lines)
}

fn styled_composer_line(segments: Vec<(Style, String)>) -> Line<'static> {
    Line::from(
        segments
            .into_iter()
            .map(|(style, text)| Span::styled(text, style))
            .collect::<Vec<_>>(),
    )
}

fn terminal_is_too_small(area: Rect) -> bool {
    area.width < MINIMUM_TERMINAL_WIDTH || area.height < MINIMUM_TERMINAL_HEIGHT
}

fn render_terminal_too_small(frame: &mut Frame<'_>, theme: &Theme) {
    let full_message = "Terminal too small";
    let message = if frame.area().width < full_message.width() as u16 {
        "Too small"
    } else {
        full_message
    };
    let message_height = if frame.area().width < message.width() as u16 {
        2
    } else {
        1
    };
    let area = centered_rect(frame.area(), frame.area().width, message_height);
    frame.render_widget(
        Paragraph::new(message)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true })
            .style(theme.feedback.warning),
        area,
    );
}

fn horizontal_padding(width: u16) -> u16 {
    if width < NARROW_TERMINAL_WIDTH { 1 } else { 2 }
}

pub(super) fn horizontally_inset(area: Rect, padding: u16) -> Rect {
    let padding = padding.min(area.width / 2);
    Rect::new(
        area.x.saturating_add(padding),
        area.y,
        area.width.saturating_sub(padding.saturating_mul(2)),
        area.height,
    )
}

fn session_content_column(available: Rect, configured: SessionContentWidth) -> Rect {
    let width = match configured {
        SessionContentWidth::Fill => available.width,
        SessionContentWidth::Maximum(maximum) => u64::from(available.width).min(maximum) as u16,
    };
    Rect::new(
        available
            .x
            .saturating_add(available.width.saturating_sub(width) / 2),
        available.y,
        width,
        available.height,
    )
}

fn in_column(area: Rect, column: Rect) -> Rect {
    Rect::new(column.x, area.y, column.width, area.height)
}

/// Draws `slot` into `area`, answering where the presses its built-in content
/// carries landed: beneath any failures it reports, and only on rows `area`
/// had room for.
fn render_slot(
    frame: &mut Frame<'_>,
    area: Rect,
    slot: RenderedSlot<Line<'static>>,
    theme: &Theme,
) -> Vec<(PointableSpan, SemanticInvocation)> {
    let failures = slot.failures.len();
    let presses = slot
        .presses
        .iter()
        .filter_map(
            |SlotPress {
                 line,
                 columns,
                 invocation,
             }| {
                let row = u16::try_from(failures + line)
                    .ok()
                    .filter(|row| *row < area.height)?;
                let column = |offset: usize| {
                    area.x
                        .saturating_add(u16::try_from(offset).unwrap_or(u16::MAX))
                        .min(area.right())
                };
                Some((
                    PointableSpan::new(area.y + row, column(columns.start)..column(columns.end)),
                    invocation.clone(),
                ))
            },
        )
        .collect();
    frame.render_widget(
        Paragraph::new(rendered_slot_lines(slot, area.width, theme)),
        area,
    );
    presses
}

fn rendered_slot_lines(
    slot: RenderedSlot<Line<'static>>,
    width: u16,
    theme: &Theme,
) -> Vec<Line<'static>> {
    slot.failures
        .into_iter()
        .map(|failure| {
            Line::styled(
                truncate_to_width(
                    &format!("Extension error · {}: {}", failure.slot, failure.message),
                    usize::from(width),
                ),
                theme.feedback.error,
            )
        })
        .chain(slot.content)
        .collect()
}

fn connection_status_text(state: &TuiState, detail: ResponsiveDetail) -> String {
    if detail.shows_secondary() {
        return status_text(state);
    }
    if state.model.connection().fatal_error().is_some() {
        "Connection failed".to_owned()
    } else if state.model.connection().manually_stopped() {
        "Server stopped".to_owned()
    // As the wide line does, this reports the Server of what is in view and
    // no other.
    } else if state.model.open_origin().remote_name().is_some()
        && state
            .presented_recovery(state.model.open_origin())
            .is_some()
    {
        "Unreachable".to_owned()
    } else if state
        .presented_recovery(state.model.open_origin())
        .is_some()
    {
        "Recovering".to_owned()
    } else if state.model.connection().identity().is_some() {
        "Connected".to_owned()
    } else {
        "Connecting".to_owned()
    }
}

/// The glyph the Remote `name` is drawn beside: the Icon chosen for it, or
/// the plain monitor where none was.
fn remote_glyph(state: &TuiState, name: &str) -> char {
    state.remote_icon(name).unwrap_or(shaman_icons::MONITOR)
}

fn centered_rect(area: Rect, preferred_width: u16, preferred_height: u16) -> Rect {
    let width = preferred_width.min(area.width);
    let height = preferred_height.min(area.height);
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

fn status_text(state: &TuiState) -> String {
    if let Some(error) = state.model.connection().fatal_error() {
        return format!("Connection failed: {error}");
    }
    if state.model.connection().manually_stopped() {
        return state.model.connection().identity().map_or_else(
            || "Shared server stopped intentionally".to_owned(),
            |identity| {
                format!(
                    "Shared server stopped intentionally | {}",
                    server_identity_text(identity)
                )
            },
        );
    }
    // Recovery is reported for the Server of what is in view and no other:
    // another Remote's loss is its Sidebar row's to say. A loss inside
    // its grace period is reported nowhere at all, here least of all — the
    // status line is what a reader watches.
    if let Some(recovery) = state.presented_recovery(state.model.open_origin()) {
        if let Some(remote) = state.model.open_origin().remote_name() {
            let why = state
                .unreachable_reason(state.model.open_origin())
                .map(|reason| format!(" · {}", unreachable_reason::brief(reason)))
                .unwrap_or_default();
            return format!(
                "{remote} is unreachable{why} (attempt {}, retry in {})",
                recovery.attempt,
                retry_countdown(recovery.retry_in)
            );
        }
        let last_server = state.model.connection().identity().map_or_else(
            || "no previous server".to_owned(),
            |identity| format!("last server pid {}", identity.pid),
        );
        return format!(
            "Recovering (attempt {}, retry in {:?}) | {last_server}",
            recovery.attempt, recovery.retry_in
        );
    }
    match state.model.connection().identity() {
        Some(identity) => format!("Connected | {}", server_identity_text(identity)),
        None => "Connecting to Shaman server...".to_owned(),
    }
}

fn server_identity_text(identity: &ServerIdentity) -> String {
    format!(
        "pid {} | server {}",
        identity.pid,
        &identity.instance_id.to_string()[..8]
    )
}

fn status_style(state: &TuiState, theme: &Theme) -> Style {
    if state.model.connection().fatal_error().is_some() {
        theme.feedback.error
    } else if state.model.connection().identity().is_some()
        && state
            .presented_recovery(state.model.open_origin())
            .is_none()
        && !state.model.connection().manually_stopped()
    {
        theme.feedback.success
    } else {
        theme.feedback.warning
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use ratatui::{
        Terminal,
        backend::TestBackend,
        buffer::{Buffer, Cell},
        style::{Color, Style},
    };
    use uuid::Uuid;

    use super::super::{
        slots::{
            Placement, PromptContextSlotContext, PromptFooterSlotContext, RenderSlots,
            TestContribution,
        },
        state::{Application, ApplicationEvent},
    };
    use super::{session_footer_metrics_text, truncate_middle_to_width};
    use crate::{
        managed_client::{ManagedEvent, SessionEvent},
        protocol::{
            AsideSettings, AsideVisibility, EffectiveSettings, Health, LifecycleState,
            ModelAvailability, ServerIdentity, Session, SessionContentWidth, SessionId,
            SessionRevision, SessionSettings, SessionSnapshot, SessionStatus, SessionTimestamp,
            SettingsSnapshot, SidebarSettings, SidebarVisibility, Workspace,
        },
    };

    /// Exercise the Session renderer directly: the enclosing terminal shell
    /// shows its size notice below 28 columns, but slots must also behave in
    /// smaller content areas supplied by a layout.
    /// A Session with nothing in it but `context_fill`, whose footer metrics
    /// a test then fills in.
    fn metrics_snapshot(
        workspace: &std::path::Path,
        context_fill: Option<crate::protocol::ContextFill>,
    ) -> SessionSnapshot {
        SessionSnapshot {
            linked_issues: Vec::new(),
            linked_pull_requests: Vec::new(),
            title: String::new(),
            title_pending: false,
            icon: None,
            session: Session {
                pending_move: None,
                checkout: None,
                context_fill,
                prompt_cache: None,
                id: SessionId::new(),
                execution_directory: crate::protocol::ExecutionDirectory {
                    path: workspace.to_owned(),
                },
                workspace: Workspace::directory(workspace.to_owned()),
                agent_selection: None,
                agent_selection_availability: ModelAvailability::Available,
                approval_posture: None,
                status: SessionStatus::Active,
                working_since: None,
                monitoring_since: None,
                parent: None,
                remote_parent: None,
            },
            revision: SessionRevision::INITIAL,
            prompts: Vec::new(),
            turns: Vec::new(),
            messages: Vec::new(),
            activities: Vec::new(),
            transcript: Vec::new(),
            subagent_interventions: Vec::new(),
            pending_approvals: Vec::new(),
            submitting_approvals: Vec::new(),
            pending_approvals_revision: crate::protocol::SessionRevision(0),
            watches: Vec::new(),
            waiting_on_subagents: None,
            running_subagents: 0,
            current_model: None,
            subagent_usage: None,
            total_cost: None,
            own_cost: None,
            attachments: Vec::new(),
            queued_delegations: 0,
        }
    }

    #[test]
    fn a_countdown_above_the_composer_reads_minutes_and_two_figures_of_seconds() {
        assert_eq!(super::countdown(1), "0:01");
        assert_eq!(super::countdown(45), "0:45");
        assert_eq!(super::countdown(60), "1:00");
        assert_eq!(super::countdown(61), "1:01");
        assert_eq!(super::countdown(720), "12:00");
    }

    #[test]
    fn a_middle_cut_keeps_both_ends_and_gives_an_odd_column_to_the_end() {
        for (value, width, expected) in [
            ("abcdefghij", 10, "abcdefghij"),
            ("abcdefghij", 7, "abc…hij"),
            ("abcdefghij", 6, "ab…hij"),
            ("abcdefghij", 2, "…j"),
            ("abcdefghij", 1, "…"),
            ("abcdefghij", 0, ""),
            // A wide character that would overrun its half is left out whole.
            ("界界界界界", 6, "界…界"),
            ("界界界界界", 3, "…界"),
        ] {
            assert_eq!(truncate_middle_to_width(value, width), expected, "{width}");
        }
    }

    #[test]
    fn cost_footer_states_own_cost_beside_tree_cost_and_drops_own_first() {
        use crate::protocol::{ContextFill, Cost, CostTotal};
        let cost = |usd, is_partial| {
            Some(CostTotal {
                cost: Cost::from_usd(usd).unwrap(),
                is_partial,
            })
        };
        let workspace = tempfile::tempdir().unwrap();
        let fill = ContextFill {
            occupied_tokens: 12_400,
            capacity_tokens: Some(200_000),
        };
        let mut parent = metrics_snapshot(workspace.path(), Some(fill));
        parent.total_cost = cost(242.97, false);
        parent.own_cost = cost(48.92, false);
        for (width, expected) in [
            (80, "12.4K (6%) · $48.92 ($242.97)"),
            (29, "12.4K (6%) · $48.92 ($242.97)"),
            (28, "12.4K (6%) · $242.97"),
            (19, "12.4K (6%)"),
        ] {
            assert_eq!(
                session_footer_metrics_text(&parent, width).as_deref(),
                Some(expected),
                "width {width}"
            );
        }
        let mut unfilled = parent.clone();
        unfilled.session.context_fill = None;
        for (width, expected) in [
            (80, Some("$48.92 ($242.97)")),
            (7, Some("$242.97")),
            (6, None),
        ] {
            assert_eq!(
                session_footer_metrics_text(&unfilled, width).as_deref(),
                expected,
                "width {width} without context fill"
            );
        }

        let mut leaf = unfilled.clone();
        leaf.own_cost = leaf.total_cost;
        assert_eq!(
            session_footer_metrics_text(&leaf, 80).as_deref(),
            Some("$242.97"),
            "a session whose descendants added nothing states one figure"
        );
        leaf.own_cost = None;
        assert_eq!(
            session_footer_metrics_text(&leaf, 80).as_deref(),
            Some("$242.97"),
            "an unknown own cost is absent rather than drawn"
        );

        let mut zeroes = unfilled.clone();
        zeroes.total_cost = cost(0.10, true);
        zeroes.own_cost = cost(0.0, true);
        assert_eq!(
            session_footer_metrics_text(&zeroes, 80).as_deref(),
            Some("$0.00 ($0.10)"),
            "a known-zero partial own cost stays visible"
        );
        zeroes.own_cost = cost(0.0, false);
        assert_eq!(
            session_footer_metrics_text(&zeroes, 80).as_deref(),
            Some("$0.10"),
            "a settled zero is hidden per figure"
        );
        zeroes.total_cost = cost(0.0, true);
        assert_eq!(
            session_footer_metrics_text(&zeroes, 80).as_deref(),
            Some("$0.00"),
            "a known-zero partial tree cost stays visible beside a hidden own zero"
        );
    }

    #[test]
    fn context_fill_footer_drops_cost_then_count_and_hides_unfit_minimum() {
        use crate::protocol::{ContextFill, Cost, CostTotal, UsageTotal};
        for capacity in [Some(200_000), None] {
            let workspace = tempfile::tempdir().unwrap();
            let mut snapshot = metrics_snapshot(
                workspace.path(),
                Some(ContextFill {
                    occupied_tokens: 12_400,
                    capacity_tokens: capacity,
                }),
            );
            snapshot.subagent_usage = Some(UsageTotal {
                cost: Cost::from_usd(0.42),
                ..UsageTotal::default()
            });
            let mut partial_zero = snapshot.clone();
            partial_zero.session.context_fill = None;
            partial_zero.total_cost = Some(CostTotal {
                cost: Cost::from_nano_usd(0),
                is_partial: true,
            });
            assert_eq!(
                session_footer_metrics_text(&partial_zero, 30).as_deref(),
                Some("$0.00"),
                "a known-zero partial total remains visible"
            );
            let mut application = Application::default();
            application
                .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(snapshot)))
                .unwrap();
            let cases: &[(u16, &str)] = if capacity.is_some() {
                &[
                    (80, "12.4K (6%) · $0.42"),
                    (17, "12.4K (6%)"),
                    (9, "6%"),
                    (3, ""),
                ]
            } else {
                &[(80, "12.4K · $0.42"), (10, "12.4K"), (6, "")]
            };
            for &(width, expected) in cases {
                let mut terminal = Terminal::new(TestBackend::new(width, 25)).unwrap();
                terminal
                    .draw(|frame| {
                        super::render_session(
                            frame,
                            &application.state,
                            frame.area(),
                            &application.slots,
                            &application.theme,
                            false,
                        );
                    })
                    .unwrap();
                let rows = rendered_rows_from_buffer(terminal.backend().buffer());
                let footer = rows.last().unwrap();
                assert!(
                    footer.contains(expected),
                    "width {width}: expected {expected}, got {footer}"
                );
                if width < 20 {
                    assert!(!footer.contains('$'), "Cost drops first: {footer}");
                }
                if expected == "6%" {
                    assert!(!footer.contains('K'));
                }
                if expected.is_empty() {
                    assert!(
                        !footer.contains('%') && !footer.contains('K'),
                        "partial measurements stay hidden: {footer}"
                    );
                }
            }
        }
    }

    fn rendered_buffer(application: &Application) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).expect("create test terminal");
        terminal
            .draw(|frame| application.render(frame))
            .expect("render headless TUI application");
        terminal.backend().buffer().clone()
    }

    fn rendered_rows(application: &Application) -> Vec<String> {
        rendered_rows_from_buffer(&rendered_buffer(application))
    }

    fn text_cell<'a>(buffer: &'a Buffer, needle: &str) -> &'a Cell {
        for (y, row) in rendered_rows_from_buffer(buffer).into_iter().enumerate() {
            if let Some(byte_offset) = row.find(needle) {
                let x = row[..byte_offset].chars().count() as u16;
                return buffer.cell((x, y as u16)).expect("text cell is in bounds");
            }
        }
        panic!("rendered frame did not contain {needle:?}");
    }

    fn rendered_rows_from_buffer(buffer: &Buffer) -> Vec<String> {
        buffer
            .content()
            .chunks(buffer.area.width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    #[test]
    fn pairing_login_explains_the_saved_entry_before_asking_to_add_it() {
        use shaman_client_model::invite::VerificationAnswer;
        let mut app = Application::default();
        let address = "https://relay.example.org";
        let state = &mut app.state;
        state.model.relay_listing(&shaman_protocol::RelayListing {
            instance: Uuid::new_v4(),
            revision: 1,
            relays: vec![],
        });
        let preview = shaman_protocol::InvitePreview {
            hostname: "studio".into(),
            fingerprint: "issuer".into(),
            ways: vec![shaman_protocol::Way::Relay(address.into())],
            reaches_here: false,
        };
        let (request, prepare) = state
            .connect_overlay
            .begin_prepare(Some(("private".into(), preview, "studio".into())))
            .unwrap();
        let ask = state
            .model
            .verify_request(prepare, "issuer".into(), "studio".into());
        let message = state
            .model
            .receive_verification(VerificationAnswer::LoginNeeded(ask.id, address.into()))
            .unwrap()
            .unwrap_err();
        state.connect_overlay.fail_prepare(request, message);
        let screen = rendered_rows(&app).join("\n");
        assert!(
            screen.contains(address) && screen.contains("Add and log in"),
            "{screen}"
        );
        assert!(!screen.contains("private"));
        assert!(app.state.model.take_relay_request().is_none());
    }

    #[test]
    fn fatal_protocol_error_is_rendered_visibly_with_the_last_known_state() {
        let instance_id = Uuid::parse_str("c2f03bd2-b177-4e73-b33a-1fb4f3a8d002")
            .expect("parse fixture instance ID");
        let mut application = Application::default();
        application.state.apply(ManagedEvent::Connected(Health::new(
            ServerIdentity {
                instance_id,
                pid: 42_424,
                protocol_version: 1,
                build_identity: "shaman@test".to_owned(),
            },
            LifecycleState::Ready,
        )));
        application.state.apply(ManagedEvent::Fatal(
            "server sent unknown event type 'future_event'".to_owned(),
        ));

        let screen = rendered_rows(&application).join("\n");
        assert!(!screen.contains("▀█▙▟█▙▟█▀"));
        assert!(screen.contains("Connection failed"));
        assert!(screen.contains("unknown event type 'future_event'"));
    }

    #[test]
    fn named_slots_compose_in_order_and_isolate_failed_contributions() {
        let slots = RenderSlots::testing([
            TestContribution::landing_footer(Placement::Prepend, Ok("prepend")),
            TestContribution::landing_footer(Placement::Replace, Err("replacement failed")),
            TestContribution::landing_footer(Placement::Append, Ok("append one")),
            TestContribution::landing_footer(Placement::Append, Ok("append two")),
        ]);
        let mut application = Application {
            slots,
            ..Application::default()
        };
        application.state.apply(ManagedEvent::Connected(Health::new(
            ServerIdentity {
                instance_id: uuid::Uuid::nil(),
                pid: 42_424,
                protocol_version: 1,
                build_identity: "shaman@test".to_owned(),
            },
            LifecycleState::Ready,
        )));

        let rows = rendered_rows(&application);
        let prepend = rows.iter().position(|row| row.contains("prepend")).unwrap();
        let default = rows
            .iter()
            .position(|row| row.contains("Agent unavailable"))
            .unwrap();
        let append_one = rows
            .iter()
            .position(|row| row.contains("append one"))
            .unwrap();
        let append_two = rows
            .iter()
            .position(|row| row.contains("append two"))
            .unwrap();
        let failure = rows
            .iter()
            .position(|row| row.contains("Extension error · landing.footer"))
            .unwrap();

        assert!(prepend < default);
        assert!(default < append_one);
        assert!(append_one < append_two);
        assert!(failure < prepend);

        let slots = RenderSlots::testing([
            TestContribution::landing_footer(Placement::Prepend, Ok("prepend")),
            TestContribution::landing_footer(Placement::Replace, Ok("replacement one")),
            TestContribution::landing_footer(Placement::Replace, Ok("replacement two")),
            TestContribution::landing_footer(Placement::Append, Ok("append")),
        ]);
        let application = Application {
            slots,
            ..Application::default()
        };
        let screen = rendered_rows(&application).join("\n");
        assert!(screen.contains("prepend"));
        assert!(screen.contains("replacement two"));
        assert!(screen.contains("append"));
        assert!(!screen.contains("replacement one"));
        assert!(!screen.contains("Agent unavailable"));
    }

    #[test]
    fn the_application_notice_slot_takes_contributions_even_when_startup_was_clean() {
        let slots = RenderSlots::testing([
            TestContribution::application_notice(
                Placement::Prepend,
                Ok("notice from an extension"),
            ),
            TestContribution::application_notice(Placement::Append, Err("notice failed")),
        ]);
        let application = Application {
            slots,
            ..Application::default()
        };

        let rows = rendered_rows(&application);
        let failure = rows
            .iter()
            .position(|row| row.contains("Extension error · application.notice"))
            .unwrap();
        let notice = rows
            .iter()
            .position(|row| row.contains("notice from an extension"))
            .unwrap();
        let composer = rows
            .iter()
            .position(|row| row.contains("Type a prompt"))
            .unwrap();

        assert!(
            failure < notice,
            "a failed contribution reports above the slot"
        );
        assert!(
            notice < composer,
            "the notice sits above the landing rather than over it"
        );
    }

    #[test]
    fn session_slots_render_with_their_typed_session_context() {
        let session_id = SessionId::new();
        let slots = RenderSlots::testing([
            TestContribution::session_composer_top(Placement::Append, Ok("composer top")),
            TestContribution::working_indicator(Placement::Prepend, Ok("indicator extension"))
                .styled(Style::default().fg(Color::LightMagenta)),
            TestContribution::working_indicator(Placement::Append, Err("indicator failed")),
            TestContribution::prompt_footer_context(Placement::Append, Ok("context extension")),
            TestContribution::prompt_footer(Placement::Append, Ok("footer extension")),
        ]);
        let mut application = Application {
            slots,
            ..Application::default()
        };
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
                SessionSnapshot {
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                    title: String::new(),
                    title_pending: false,
                    icon: None,
                    session: Session {
                        pending_move: None,
                        checkout: None,
                        context_fill: None,
                        prompt_cache: None,
                        id: session_id,
                        execution_directory: crate::protocol::ExecutionDirectory {
                            path: PathBuf::from("/workspace"),
                        },
                        workspace: Workspace::directory(PathBuf::from("/workspace")),
                        agent_selection: None,
                        agent_selection_availability: ModelAvailability::Available,
                        approval_posture: None,
                        status: SessionStatus::Active,
                        working_since: Some(SessionTimestamp(1)),
                        monitoring_since: None,
                        parent: None,
                        remote_parent: None,
                    },
                    revision: SessionRevision::INITIAL,
                    prompts: Vec::new(),
                    turns: Vec::new(),
                    messages: Vec::new(),
                    activities: Vec::new(),
                    transcript: Vec::new(),
                    subagent_interventions: Vec::new(),
                    pending_approvals: Vec::new(),
                    submitting_approvals: Vec::new(),
                    pending_approvals_revision: crate::protocol::SessionRevision(0),
                    watches: Vec::new(),
                    waiting_on_subagents: None,
                    running_subagents: 0,
                    current_model: None,
                    subagent_usage: None,
                    total_cost: None,
                    own_cost: None,
                    attachments: Vec::new(),
                    queued_delegations: 0,
                },
            )))
            .expect("hydrate test Application");

        let buffer = rendered_buffer(&application);
        let screen = rendered_rows_from_buffer(&buffer).join("\n");
        assert!(screen.contains("composer top"));
        assert!(screen.contains("indicator extension"));
        assert!(screen.contains("Working"));
        assert!(screen.contains("Agent unavailable · context extension"));
        assert!(screen.contains("footer extension"));
        assert!(screen.contains("Extension error · session.working_indicator: indicator failed"));
        assert_eq!(
            text_cell(&buffer, "indicator extension").fg,
            Color::LightMagenta
        );
        assert_ne!(text_cell(&buffer, "Working").fg, Color::LightMagenta);
    }

    #[test]
    fn session_extension_contexts_receive_the_effective_column_width() {
        let session_id = SessionId::new();
        let mut application = Application {
            slots: RenderSlots::testing_session_column_widths(),
            ..Application::default()
        };
        application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::SettingsSnapshot(
                SettingsSnapshot {
                    settings: EffectiveSettings {
                        session: SessionSettings {
                            content_width: SessionContentWidth::Maximum(60),
                        },
                        sidebar: SidebarSettings {
                            initial_visibility: SidebarVisibility::Hidden,
                            ..SidebarSettings::default()
                        },
                        aside: AsideSettings {
                            initial_visibility: AsideVisibility::Hidden,
                            ..AsideSettings::default()
                        },
                        ..EffectiveSettings::default()
                    },
                    pinned: [("session.contentWidth".to_owned(), PathBuf::new())].into(),
                    diagnostics: Vec::new(),
                },
            )))
            .expect("receive session content width");
        application
            .handle_event(ApplicationEvent::Session(SessionEvent::snapshot(
                SessionSnapshot {
                    linked_issues: Vec::new(),
                    linked_pull_requests: Vec::new(),
                    title: String::new(),
                    title_pending: false,
                    icon: None,
                    session: Session {
                        pending_move: None,
                        checkout: None,
                        context_fill: None,
                        prompt_cache: None,
                        id: session_id,
                        execution_directory: crate::protocol::ExecutionDirectory {
                            path: PathBuf::from("/workspace"),
                        },
                        workspace: Workspace::directory(PathBuf::from("/workspace")),
                        agent_selection: None,
                        agent_selection_availability: ModelAvailability::Available,
                        approval_posture: None,
                        status: SessionStatus::Idle,
                        working_since: None,
                        monitoring_since: None,
                        parent: None,
                        remote_parent: None,
                    },
                    revision: SessionRevision::INITIAL,
                    prompts: Vec::new(),
                    turns: Vec::new(),
                    messages: Vec::new(),
                    activities: Vec::new(),
                    transcript: Vec::new(),
                    subagent_interventions: Vec::new(),
                    pending_approvals: Vec::new(),
                    submitting_approvals: Vec::new(),
                    pending_approvals_revision: crate::protocol::SessionRevision(0),
                    watches: Vec::new(),
                    waiting_on_subagents: None,
                    running_subagents: 0,
                    current_model: None,
                    subagent_usage: None,
                    total_cost: None,
                    own_cost: None,
                    attachments: Vec::new(),
                    queued_delegations: 0,
                },
            )))
            .expect("hydrate test Application");

        let screen = rendered_rows(&application).join("\n");
        assert!(screen.contains("composer extension width 60"));
        assert!(screen.contains("footer extension width 60"));
    }

    #[test]
    fn empty_session_context_collapses_the_prompt_footer() {
        let session_id = SessionId::new();
        let footer = RenderSlots::builtins().prompt_footer(
            &PromptFooterSlotContext {
                session_id,
                width: 80,
            },
            &PromptContextSlotContext {
                session_id,
                agent: Vec::new(),
                usage: None,
                update: None,
            },
        );
        assert_eq!(footer.height(), 0);
    }
}

#[cfg(test)]
mod pairing_tests {
    use super::*;
    use crate::protocol::{InvitePreview, PreparedInvite, Remote, RemoteStatus};
    #[test]
    fn pairing_dismissing_retry_saving_leaves_the_next_invite_independent() {
        use crate::protocol::{
            InviteCompletion, InviteVerification, PrepareInviteRequest, RedeemInviteRequest,
        };
        use shaman_client_model::invite::{PairCommand, ReviewLease, VerificationAnswer, Verified};
        struct Lease;
        impl ReviewLease for Lease {}
        let mut app = crate::tui::Application::new(std::env::temp_dir(), Default::default());
        for text in ["first", "another"] {
            let model = &mut app.state.model;
            let ask = model.verify_request(
                PrepareInviteRequest {
                    invite: text.into(),
                    ways: vec![],
                },
                "issuer".into(),
                "studio".into(),
            );
            let review = InviteVerification {
                reference: uuid::Uuid::new_v4(),
                previous: vec![],
                replaces_offer: false,
                terms: PreparedInvite {
                    hostname: "studio".into(),
                    fingerprint: "issuer".into(),
                    grant: Default::default(),
                    serving_share: None,
                    supports_network_sharing_review: false,
                    retained_identity: false,
                    existing_local_share: None,
                    initial_local_share: false,
                },
            };
            model.receive_verification(VerificationAnswer::Prepared(
                ask.id,
                Box::new(Ok(Verified {
                    review,
                    lease: std::sync::Arc::new(Lease),
                })),
            ));
            let command = model
                .retry_pairing_save()
                .or_else(|| {
                    model.confirm_pairing(RedeemInviteRequest::unreviewed(
                        text.into(),
                        Some("studio".into()),
                        vec![],
                        false,
                    ))
                })
                .unwrap();
            assert!(matches!(command, PairCommand::Confirm(_)));
            let remote = Remote {
                edit_revision: uuid::Uuid::new_v4(),
                name: "studio".into(),
                fingerprint: "issuer".into(),
                status: RemoteStatus::Available,
                ways: vec![],
                icon: None,
                capabilities: None,
                posture_ceiling: None,
                identity: None,
                network_sharing: Default::default(),
            };
            model.finish_pairing(
                command.reference(),
                Ok(&InviteCompletion::RetrySaving(remote)),
            );
            assert!(model.pairing().needs_save());
            app.invoke_semantic(shaman_client_model::commands::SemanticCommandId::ConnectClose)
                .unwrap();
            assert!(!app.state.model.pairing().needs_save());
        }
    }

    #[test]
    fn pairing_labels_same_name_replacement_dismissal_and_uncertainty() {
        let mut state = TuiState::new(std::env::temp_dir());
        let overlay = &mut state.connect_overlay;
        let remote = Remote {
            edit_revision: uuid::Uuid::new_v4(),
            name: "studio".into(),
            fingerprint: "issuer".into(),
            status: RemoteStatus::Available,
            ways: vec![],
            icon: None,
            capabilities: None,
            posture_ceiling: None,
            identity: None,
            network_sharing: Default::default(),
        };
        overlay.load_remotes(vec![remote.clone()], &crate::protocol::Origin::Local);
        for dismiss in [true, false] {
            let preview = InvitePreview {
                hostname: "studio".into(),
                fingerprint: "issuer".into(),
                ways: vec![],
                reaches_here: false,
            };
            let (id, _) = overlay
                .begin_prepare(Some(("private".into(), preview, "studio".into())))
                .unwrap();
            overlay.show_prepared(
                id,
                PreparedInvite {
                    hostname: "studio".into(),
                    fingerprint: "issuer".into(),
                    grant: Default::default(),
                    serving_share: None,
                    supports_network_sharing_review: false,
                    retained_identity: true,
                    existing_local_share: None,
                    initial_local_share: false,
                },
            );
            let details = overlay.details().unwrap();
            let keys = |replace, retry| {
                pair_back_keys(&details, &PairBackOption::Offerable, replace, retry)
            };
            assert!(keys(false, false).contains("Enter pair ·"));
            assert!(keys(true, false).contains("Enter pair again"));
            assert_eq!(keys(true, true), "Enter retry saving · Esc close");
            let (request, commit) = overlay.begin_redemption().unwrap();
            assert_eq!(commit.name.as_deref(), Some("studio"));
            if dismiss {
                overlay.back();
            }
            overlay.pairing_uncertain(request);
            if dismiss {
                assert!(overlay.invite_entry().is_none());
            } else {
                assert_eq!(
                    overlay.invite_entry(),
                    Some(("", Some(shaman_client_model::invite::UNCERTAIN)))
                );
            }
        }
    }
}
