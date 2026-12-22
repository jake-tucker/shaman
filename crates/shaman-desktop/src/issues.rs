//! The Issues browser (ADR-0110): the issues of every Server this app reaches, in the window's own three panes.
//!
//! The Sidebar becomes the inbox ([`inbox`]), headed by the way back to the Sessions over the strip that always stands
//! at its foot; the main view is the reader ([`reader`]), an issue's body, what happened to it and its comments; and
//! the Aside is the inspector ([`inspector`]): what may be done with the issue and what it is linked to. They give way
//! to a narrow window as the panes always do, the Aside first, and what each alone held is then offered where it can
//! still be seen: "Start a session" in the reader's head, and "Sessions" in the band.
//!
//! What any of it means is the shared model's (`shaman-client-model`'s [`IssuesBrowser`], the TUI's too): the window
//! holds the text of each field as it is edited, which of its own menus is open, and which images are in view. All a
//! reader does here is an [`IssuesAct`], whichever of a key, a press or a later plugin asks it, and goes through
//! [`Window::run_issues`]. The model's sheets are drawn where a pointer expects them: a comment and an edit in the
//! reader, a picker beside what it changes ([`popovers`]), and only an issue being filed over the window ([`create`]).
//!
//! Anyone may write an issue, so a body is drawn by [`body`] alone, which says what it keeps to.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::time::Duration;

use rune::{El, Icon, Key as RuneKey, KeyEvent, TextEdit, Tx};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use shaman_client_model::chord::Chord;
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::forge_guidance::GuidanceAction;
use shaman_client_model::forge_media::ForgeMedia;
use shaman_client_model::issues::{
    ActiveSession, CreateField, CreateStep, CreateTarget, FilterChoice, InspectorItem, IssueAt,
    IssuesAnswer, IssuesBrowser, IssuesFocus, IssuesOutcome, IssuesSheet, OriginScope,
    StartFromIssue, TextField, ThreadItem, ViewId,
};
use shaman_client_model::landing::LandedBy;
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{IssueReactionKind, SessionReference};

use crate::chords::ListStep;
use crate::composer::bare;
use crate::run::Ask;
use crate::window::Window;

pub(crate) mod body;
pub(crate) mod create;
pub(crate) mod inbox;
pub(crate) mod inspector;
pub(crate) mod parts;
pub(crate) mod popovers;
pub(crate) mod reader;
#[cfg(test)]
mod tests;

use body::Said;

/// How many rows of a thread past those in view may still hold an image near it: an image is near within some hundreds
/// of points ([`body`]), and no row is shorter than a line.
const ROWS_NEAR: usize = 24;

/// Element key of the toggle in the Sidebar's foot.
pub(crate) const ISSUES_BUTTON_KEY: &str = "sidebar-issues";

/// An issue's mark: a ring with a dot in it.
pub(crate) static ISSUES_ICON: Icon = Icon {
    name: "shaman-issues",
    view: 16.0,
    body: r#"<circle cx="8" cy="8" r="5.75" fill="none" stroke="currentColor" stroke-width="1.25"/><circle cx="8" cy="8" r="1.6" fill="currentColor"/>"#,
};

/// What a reader may do in the browser.
#[derive(Clone, Debug)]
pub(crate) enum IssuesAct {
    /// Leaves for the Sessions.
    Close,
    Refresh,
    NewIssue,
    Select(IssueAt),
    /// Moves the inbox's selection.
    Step(ListStep),
    /// Searches for the words typed, or opens the issue whose address was.
    Search,
    OpenViews,
    View(ViewId),
    /// Opens or shuts the menu of the Servers read.
    Origins,
    Origin(OriginScope),
    /// Opens or shuts the filters.
    Filters,
    Filter(FilterChoice),
    ResetFilters,
    LoadMore,
    LoadOlder,
    /// Carries out one of the inspector's items.
    Inspect(InspectorItem),
    Unlink(SessionReference),
    Edit,
    SaveEdit,
    /// Asks to let go of the edit, where anything was changed.
    CancelEdit,
    KeepEditing,
    DiscardEdit,
    SendComment,
    /// Gives a reaction to the issue, or to the comment named, or takes it back.
    React(Option<String>, IssueReactionKind),
    /// Opens the reactions that may be given to either.
    Reactions(Option<String>),
    Timeline,
    OpenOnTracker,
    Guidance(GuidanceAction),
    DismissNotice,
    /// Focuses the open sheet's row at this place, and carries it out.
    SheetRow(usize),
    /// Moves focus among the open sheet's rows.
    SheetStep(ListStep),
    /// Carries out the row focus stands on.
    SheetActivate,
    /// Sends what the open sheet holds.
    SheetSubmit,
    /// Steps back out of the open sheet.
    SheetBack,
    NameView,
    RenameView(usize),
    RemoveView(usize),
    KeepView,
    /// Has the Saved View shown keep the filters now shown.
    RefilterView,
    ChooseTarget(CreateTarget),
    /// Goes on with the issue being filed, its discarding asked for once.
    KeepFiling,
    /// Shuts the dialog an issue is filed in: at once from its first step, and as stepping back from its form.
    CloseCreate,
    /// Turns whom a comment is seen by to the next its tracker tells apart.
    Audience,
    /// Opens the labels or assignees of the issue being filed, or turns its link over.
    CreateField(CreateField),
}

/// What the window holds of the browser beside the shared model's state.
#[derive(Default)]
pub(crate) struct IssuesView {
    /// Whether the filters stand open.
    pub(crate) filters_open: bool,
    /// Whether the menu of the Servers read does.
    pub(crate) origins_open: bool,
    pub(crate) fields: Fields,
    /// The issue the fields of the reader were last of.
    fields_of: Option<IssueAt>,
    /// Where the images in or near view stand, by the key each is drawn under: the issue, what of it says it, and its
    /// place there. Which image that is follows from what is said there now.
    in_view: BTreeMap<String, (IssueAt, Said, usize)>,
    /// Which of the thread's rows are in view, as the list that draws it last said.
    rows_in_view: std::ops::Range<usize>,
    /// Which of them its Server was last asked for.
    shown: Vec<ForgeMedia>,
    /// The bodies last drawn, made ready to draw.
    bodies: RefCell<body::Bodies>,
}

/// Each field's text as the reader edits it, with its caret: handed to the model on each edit, and taken from it
/// wherever the two differ, so a field never shows what would not be sent.
#[derive(Default)]
pub(crate) struct Fields {
    pub(crate) search: TextEdit,
    pub(crate) comment: TextEdit,
    pub(crate) edit_title: TextEdit,
    pub(crate) edit_body: TextEdit,
    pub(crate) view_name: TextEdit,
    /// The words narrowing the open picker.
    pub(crate) query: TextEdit,
    pub(crate) labels: TextEdit,
    pub(crate) assignee: TextEdit,
    pub(crate) create_title: TextEdit,
    pub(crate) create_body: TextEdit,
}

/// Has `edit` hold `text`, its caret left alone where it already does.
fn hold(edit: &mut TextEdit, text: &str) {
    if edit.text != text {
        crate::pickers::sync_edit(edit, text);
    }
}

/// A handler doing `act`.
pub(crate) fn does(act: IssuesAct) -> impl Fn(&mut Window, &mut Tx) + Clone + 'static {
    move |window: &mut Window, tx: &mut Tx| {
        window.run_issues(act.clone(), tx);
    }
}

/// The toggle in the Sidebar's foot, beside the one for Metrics.
pub(crate) fn sidebar_button(window: &Window, kit: &Kit) -> El {
    let active = window.issues_open();
    // One name, pressed or not: which it is says whether it opens or closes.
    let label = shaman_client_model::issues::ISSUES;
    let mut button = IconButton::new(&ISSUES_ICON)
        .variant(if active {
            IconButtonVariant::Ghost
        } else {
            IconButtonVariant::GhostMuted
        })
        .control_size(ControlSize::Small)
        .pressed(active)
        .label(label)
        .on_press(Window::toggle_issues)
        .build(kit)
        .key(ISSUES_BUTTON_KEY)
        .preserve_focus_on_press(true);
    if let Some(chord) =
        crate::chords::command_label(window.platform, SemanticCommandId::IssuesToggle)
    {
        button = button
            .help(crate::chords::tooltip_with_chord(label, &chord))
            .shortcut_hint(chord);
    } else {
        button = button.help(label);
    }
    button
}

impl Window {
    /// Whether the browser stands in the panes.
    pub(crate) fn issues_open(&self) -> bool {
        self.model.issues().is_open()
    }

    /// Whether an issue is being filed, over the window.
    pub(crate) fn issue_dialog_open(&self) -> bool {
        self.issues_open() && matches!(self.model.issues().sheet(), Some(IssuesSheet::Create(_)))
    }

    /// Whether a menu or a picker of the browser's stands open over the panes, taking what is pressed outside it. The
    /// filters are no such thing: they stand in the inbox, beside everything else.
    pub(crate) fn issues_menu_open(&self) -> bool {
        self.issues_open()
            && (self.issues.origins_open
                || self.model.issues().sheet().is_some_and(popovers::is_one))
    }

    /// What the model asks of the Servers, for whichever reply the window makes next to carry.
    pub(crate) fn issues_asks(&mut self) -> Vec<Ask> {
        self.model
            .issues_mut()
            .take_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Issues(ask)))
            .chain(
                self.model
                    .take_pull_request_asks()
                    .into_iter()
                    .map(|ask| Ask::Runtime(RuntimeRequest::PullRequestStatuses(ask))),
            )
            .collect()
    }

    /// Opens the browser, or leaves it for the Sessions.
    pub(crate) fn toggle_issues(&mut self, tx: &mut Tx) {
        if self.issues_open() {
            self.close_issues(tx);
        } else {
            self.open_issues(tx);
        }
    }

    /// Open an issue identified independently of the current workspace and session links.
    pub(crate) fn show_linked_issue(
        &mut self,
        at: shaman_client_model::issues::IssueAt,
        tx: &mut Tx,
    ) {
        self.open_issues_quietly();
        self.model.issues_mut().show_issue(at);
        self.settle_issues();
        tx.focus_when_shown(reader::READER_KEY, false);
        self.reply(Vec::new());
    }

    pub(crate) fn open_issues(&mut self, tx: &mut Tx) {
        if self.issues_open() {
            return;
        }
        self.close_network_map_quietly();
        self.open_issues_quietly();
        if self.panes.sidebar.is_open() {
            self.issues.fields.search.focused = true;
            tx.focus_when_shown(inbox::SEARCH_KEY, false);
        } else {
            tx.focus_when_shown(reader::READER_KEY, false);
        }
        self.reply(Vec::new());
    }

    /// Opens the browser, the keys left to whoever opens it.
    pub(crate) fn open_issues_quietly(&mut self) {
        self.close_metrics_quietly();
        self.leave_aside();
        self.model.close_subagent_picker();
        self.leave_machine_choice();
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.sidebar.resting_on = None;
        self.sidebar.search.focused = false;
        self.composer.focused = false;
        self.queue.focused = false;
        self.set_model_focus(shaman_client_model::keys::FocusedSurface::Main);
        self.panes.lend_aside();
        let now = self.session_clock.now();
        self.model.issues_mut().tick(now);
        self.model.arrive_at_issues();
        if !self.panes.sidebar.is_open() {
            self.model.issues_mut().set_focus(IssuesFocus::Reader);
        }
        self.sync_issue_fields();
    }

    /// Leaves the browser and puts the Aside back, the keys left to whoever leaves it.
    pub(crate) fn close_issues_quietly(&mut self) {
        if !self.issues_open() {
            return;
        }
        let browser = self.model.issues_mut();
        browser.set_aside_writing();
        // What is being filed stands for the reader's coming back.
        browser.leave();
        self.issues.filters_open = false;
        self.issues.origins_open = false;
        self.issues.fields.search.focused = false;
        self.issues.in_view.clear();
        self.issues.bodies.borrow_mut().clear();
        self.show_issue_media(Vec::new());
        self.forge_media.close_lightbox_quietly();
        self.panes.return_aside();
    }

    pub(crate) fn close_issues(&mut self, tx: &mut Tx) {
        if self.issues_open() {
            self.close_issues_quietly();
            self.focus_main_foot(tx);
        }
    }

    /// A run began: what the browser shows is read afresh of its Server.
    pub(crate) fn reread_issues(&mut self) {
        if self.issues_open() {
            let now = self.session_clock.now();
            self.model.reconcile_issues();
            let browser = self.model.issues_mut();
            browser.tick(now);
            browser.reread();
        }
    }

    /// Takes what one of the browser's asks came to.
    pub(crate) fn take_issues_answer(&mut self, answer: IssuesAnswer, tx: &mut Tx) {
        let now = self.session_clock.now();
        let browser = self.model.issues_mut();
        browser.tick(now);
        let before = browser.sheet().map(popovers::opened_by);
        let drilled = browser.is_drilled();
        browser.take_answer(answer);
        if !self.issues_open() {
            return;
        }
        self.follow_issues_sheet(before, tx);
        // An issue opened by its address, or just filed, is turned to whole.
        if !drilled && self.model.issues().is_drilled() {
            self.issues.fields.search.focused = false;
            tx.focus_when_shown(reader::READER_KEY, false);
        }
        self.settle_issues();
    }

    /// Does `act`. What it asks of a Server goes out at once, and what it asks of the window is done. A key held down
    /// does nothing again but move through a list.
    pub(crate) fn run_issues(&mut self, act: IssuesAct, tx: &mut Tx) {
        let walks = matches!(act, IssuesAct::Step(_) | IssuesAct::SheetStep(_));
        if !self.issues_open() || (tx.key_repeat() && !walks) {
            return;
        }
        let now = self.session_clock.now();
        let browser = self.model.issues_mut();
        browser.tick(now);
        browser.dismiss_notice();
        let before = browser.sheet().map(popovers::opened_by);
        let outcome = self.do_issues(act, tx);
        if self.issues_open() {
            self.follow_issues_sheet(before, tx);
            self.settle_issues();
        }
        self.reply(Vec::new());
        self.after_issues(outcome, tx);
    }

    fn do_issues(&mut self, act: IssuesAct, tx: &mut Tx) -> IssuesOutcome {
        let active = matches!(act, IssuesAct::NewIssue)
            .then(|| self.active_session_for_issues())
            .flatten();
        let browser = self.model.issues_mut();
        match act {
            IssuesAct::Close => self.close_issues(tx),
            IssuesAct::Refresh => browser.refresh(),
            IssuesAct::NewIssue => browser.open_create(active),
            IssuesAct::Select(at) => {
                browser.select(&at);
                // With the inbox only peeking, an issue pressed is what it was opened for.
                if !self.panes.sidebar.is_open() {
                    self.panes.sidebar.end_peek();
                    self.model.issues_mut().open_selected();
                    tx.focus_when_shown(reader::READER_KEY, false);
                }
            }
            IssuesAct::Step(step) => {
                match step {
                    ListStep::Previous => browser.select_previous(),
                    ListStep::Next => browser.select_next(),
                }
                if let Some(at) = browser.selected() {
                    let key = inbox::row_key(&at);
                    if !self.issues.fields.search.focused {
                        tx.focus(key.clone(), true);
                    }
                    tx.scroll_into_view_in(inbox::LIST_KEY, key);
                }
            }
            IssuesAct::Search => browser.confirm_search(),
            IssuesAct::OpenViews => browser.open_views_sheet(),
            IssuesAct::View(view) => {
                // A name being typed is stepped back from first.
                browser.sheet_back();
                if matches!(browser.sheet(), Some(IssuesSheet::Views(_))) {
                    browser.sheet_back();
                }
                browser.apply_view(&view);
            }
            IssuesAct::Origins => {
                self.issues.origins_open = !self.issues.origins_open;
                self.issues.filters_open = false;
            }
            IssuesAct::Origin(scope) => {
                self.issues.origins_open = false;
                browser.set_origin_scope(scope);
            }
            IssuesAct::Filters => {
                self.issues.filters_open = !self.issues.filters_open;
                self.issues.origins_open = false;
                tx.focus_when_shown(
                    if self.issues.filters_open {
                        inbox::FILTERS_PANEL_KEY
                    } else {
                        inbox::FILTERS_KEY
                    },
                    false,
                );
            }
            IssuesAct::Filter(choice) => browser.choose_filter(choice),
            IssuesAct::ResetFilters => browser.reset_filters(),
            IssuesAct::LoadMore => browser.load_more(),
            IssuesAct::LoadOlder => browser.load_older_comments(),
            IssuesAct::Inspect(item) => return browser.activate(&item),
            IssuesAct::Unlink(session) => browser.unlink_saying(&session),
            IssuesAct::Edit => {
                browser.open_edit_sheet();
                if browser.edit_written().is_some() {
                    tx.focus_when_shown(reader::EDIT_TITLE_KEY, false);
                }
            }
            IssuesAct::SaveEdit => {
                browser.open_edit_sheet_again();
                browser.sheet_submit();
                if browser.edit_written().is_none() {
                    tx.focus_when_shown(reader::EDIT_KEY, false);
                }
            }
            IssuesAct::CancelEdit => {
                browser.open_edit_sheet_again();
                browser.sheet_back();
                let asked = browser
                    .edit_written()
                    .is_some_and(|sheet| sheet.is_discarding());
                tx.focus_when_shown(
                    if asked {
                        reader::DISCARD_EDIT_KEY
                    } else {
                        reader::EDIT_KEY
                    },
                    false,
                );
            }
            IssuesAct::KeepEditing => {
                let title = self.issues.fields.edit_title.text.clone();
                browser.type_into(TextField::EditTitle, title);
                tx.focus_when_shown(reader::EDIT_TITLE_KEY, false);
            }
            IssuesAct::DiscardEdit => {
                browser.discard_edit();
                tx.focus_when_shown(reader::EDIT_KEY, false);
            }
            IssuesAct::SendComment => {
                browser.open_comment_sheet_again();
                browser.sheet_submit();
            }
            IssuesAct::React(comment, kind) => browser.react(comment, kind),
            IssuesAct::Reactions(comment) => browser.open_reactions_on(comment),
            IssuesAct::Timeline => browser.toggle_timeline(),
            IssuesAct::OpenOnTracker => return browser.open_on_tracker(),
            IssuesAct::Guidance(action) => return browser.act_on(action),
            // Every act dismisses what the last came to.
            IssuesAct::DismissNotice => {}
            IssuesAct::SheetRow(place) => {
                browser.sheet_point(place);
                let outcome = popovers::carry_out(browser);
                // From a template to the form it begins.
                if matches!(
                    browser.sheet(),
                    Some(IssuesSheet::Create(sheet)) if sheet.step == CreateStep::Form && sheet.picking.is_none()
                ) {
                    browser.read_draft_labels();
                    tx.focus_when_shown(create::TITLE_KEY, false);
                }
                return outcome;
            }
            IssuesAct::SheetStep(step) => {
                browser.sheet_move(step.delta());
                if let Some(key) = popovers::focused_row(browser) {
                    if !self.issues.fields.query.focused {
                        tx.focus(key.clone(), true);
                    }
                    tx.scroll_into_view_in(popovers::ROWS_KEY, key);
                }
            }
            IssuesAct::SheetActivate => return popovers::carry_out(browser),
            IssuesAct::SheetSubmit => browser.sheet_submit(),
            IssuesAct::SheetBack => browser.sheet_back(),
            IssuesAct::NameView => {
                browser.name_new_view();
                tx.focus_when_shown(popovers::VIEW_NAME_KEY, false);
            }
            IssuesAct::RenameView(place) => {
                browser.sheet_point(place);
                browser.rename_view();
                tx.focus_when_shown(popovers::VIEW_NAME_KEY, false);
            }
            IssuesAct::RemoveView(place) => {
                let asked = browser
                    .view_rows()
                    .get(place)
                    .is_some_and(|row| row.confirming.is_some());
                // Pointing at a row takes back what was asked of it.
                if !asked {
                    browser.sheet_point(place);
                }
                browser.remove_view();
            }
            IssuesAct::KeepView => browser.keep_view(),
            IssuesAct::RefilterView => browser.refilter_view(),
            IssuesAct::ChooseTarget(target) => browser.choose_create_target(&target),
            IssuesAct::KeepFiling => {
                let title = self.issues.fields.create_title.text.clone();
                browser.type_into(TextField::CreateTitle, title);
                tx.focus_when_shown(create::TITLE_KEY, false);
            }
            IssuesAct::CloseCreate => {
                browser.sheet_back();
                // From the form that is the first step, unless what was typed is asked after.
                if matches!(
                    browser.sheet(),
                    Some(IssuesSheet::Create(sheet)) if sheet.step == CreateStep::Template
                ) {
                    browser.sheet_back();
                }
            }
            IssuesAct::Audience => {
                browser.open_comment_sheet_again();
                browser.sheet_next(true);
            }
            IssuesAct::CreateField(field) => {
                browser.focus_create_field(field);
                return browser.sheet_activate();
            }
        }
        IssuesOutcome::Nothing
    }

    /// Carries out what an act of the browser's asks of the window.
    fn after_issues(&mut self, outcome: IssuesOutcome, tx: &mut Tx) {
        match outcome {
            IssuesOutcome::Nothing => {}
            IssuesOutcome::OpenLink(url) => self.services.links.open(tx, &url),
            IssuesOutcome::OpenIntegrationsSettings => self.open_integrations_settings(tx),
            IssuesOutcome::OpenSession(session) => self.open_linked_session(session, tx),
            IssuesOutcome::StartSession(start) => self.start_from_issue(&start, tx),
        }
    }

    /// The top-level Session open beneath the browser, which an issue filed may be linked to.
    fn active_session_for_issues(&self) -> Option<ActiveSession> {
        let open = self.model.open();
        let snapshot = open.snapshot()?;
        (!snapshot.session.is_subagent())
            .then(|| open.reference().cloned())
            .flatten()
            .map(|session| ActiveSession {
                session,
                title: snapshot.title.clone(),
            })
    }

    /// Says in the browser that `origin` is out of reach, answering whether it is.
    fn refuse_unreachable_for_issues(&mut self, origin: &shaman_protocol::Origin) -> bool {
        let Some(refusal) = self.model.connection().unreachable_refusal(origin) else {
            return false;
        };
        self.model.issues_mut().refuse(refusal);
        true
    }

    /// Leaves for a Session linking the issue, on whichever Server it lives.
    fn open_linked_session(&mut self, session: SessionReference, tx: &mut Tx) {
        if self.refuse_unreachable_for_issues(&session.origin) {
            return;
        }
        if self.model.has_departed(&session) {
            self.model.issues_mut().refuse("That session was deleted");
            return;
        }
        self.open_session(session);
        self.focus_main_foot(tx);
    }

    /// Leaves for the Landing, the issue attached to it: in the Workspace it belongs to, or in the one the reader picks
    /// where it plainly belongs to none.
    fn start_from_issue(&mut self, start: &StartFromIssue, tx: &mut Tx) {
        if self.refuse_unreachable_for_issues(&start.origin) {
            return;
        }
        self.close_issues_quietly();
        if start.origin != *self.model.landing_origin() {
            self.move_landing(start.origin.clone());
        }
        match &start.workspace {
            Some(workspace) => {
                let request = self
                    .model
                    .landing()
                    .workspace_request(self.model.landing_origin(), workspace);
                self.land_in_chosen_workspace(workspace.clone(), request, LandedBy::Beginning);
                self.model.begin_from_issue(start);
                self.show_draft();
                self.focus_main_foot(tx);
            }
            None => {
                self.leave_session();
                self.model.begin_from_issue(start);
                self.show_draft();
                self.open_workspace_picker_for(LandedBy::Beginning);
            }
        }
    }

    /// Has the browser's fields, and what is written of an issue, follow the issue now shown.
    pub(crate) fn settle_issues(&mut self) {
        self.model.issues_mut().settle_writing();
        self.sync_issue_fields();
        self.note_issue_media();
    }

    /// Where a picker the model held was closed, gives the keys back to what opened it; where one was opened, hands
    /// them to it.
    fn follow_issues_sheet(&mut self, before: Option<Option<String>>, tx: &mut Tx) {
        let now = self.model.issues().sheet();
        let opened = now.map(popovers::opened_by);
        if opened == before {
            return;
        }
        self.issues.fields.query = TextEdit::default();
        match (now, before) {
            (Some(sheet), _) if popovers::is_one(sheet) => {
                if let Some(key) = popovers::first_focus(self.model.issues()) {
                    tx.focus_when_shown(key, false);
                }
            }
            (Some(IssuesSheet::Create(_)), _) => tx.focus_when_shown(create::FIRST_KEY, false),
            (None, Some(Some(opener))) => tx.focus_when_shown(opener, false),
            _ => {}
        }
    }

    /// Has each field hold what the model does.
    fn sync_issue_fields(&mut self) {
        let browser = self.model.issues();
        let fields = &mut self.issues.fields;
        let of = browser.selected();
        if self.issues.fields_of != of {
            // Another issue's field, and what may be undone in it, is another's.
            for edit in [
                &mut fields.comment,
                &mut fields.edit_title,
                &mut fields.edit_body,
            ] {
                *edit = TextEdit::default();
            }
            self.issues.fields_of = of;
        }
        hold(&mut fields.search, browser.search());
        hold(
            &mut fields.comment,
            browser
                .comment_written()
                .map_or("", |sheet| sheet.draft.as_str()),
        );
        let (title, body) = browser.edit_written().map_or(("", ""), |sheet| {
            (sheet.title.as_str(), sheet.body.as_str())
        });
        hold(&mut fields.edit_title, title);
        hold(&mut fields.edit_body, body);
        if let Some(choices) = browser.choices() {
            hold(&mut fields.query, &choices.query);
        }
        match browser.sheet() {
            Some(IssuesSheet::Link(sheet)) => hold(&mut fields.query, &sheet.query),
            Some(IssuesSheet::Views(sheet)) => hold(
                &mut fields.view_name,
                sheet
                    .naming
                    .as_ref()
                    .map_or("", |naming| naming.name.as_str()),
            ),
            Some(IssuesSheet::Create(sheet)) => {
                hold(&mut fields.create_title, &sheet.title);
                hold(&mut fields.create_body, &sheet.body);
            }
            _ => {}
        }
        // A filter being typed is the field's until it is left.
        if !fields.labels.focused {
            hold(&mut fields.labels, &browser.filter().wire.labels.join(", "));
        }
        if !fields.assignee.focused {
            hold(
                &mut fields.assignee,
                browser.filter().assignee().unwrap_or_default(),
            );
        }
    }

    /// Hands the model `field` as it now reads, opening the sheet it is of where that was set aside.
    pub(crate) fn issue_field_edited(&mut self, field: TextField) {
        let now = self.session_clock.now();
        let fields = &self.issues.fields;
        let text = match field {
            TextField::Search => &fields.search,
            TextField::Comment => &fields.comment,
            TextField::EditTitle => &fields.edit_title,
            TextField::EditBody => &fields.edit_body,
            TextField::ViewName => &fields.view_name,
            TextField::ChoicesQuery | TextField::LinkQuery => &fields.query,
            TextField::CreateTitle => &fields.create_title,
            TextField::CreateBody => &fields.create_body,
            // Its own field stands in each filter's place.
            TextField::FilterValue => return,
        }
        .text
        .clone();
        let browser = self.model.issues_mut();
        browser.tick(now);
        browser.dismiss_notice();
        match field {
            TextField::Search if text.trim().is_empty() => {
                browser.clear_search();
            }
            TextField::Search => browser.type_search(text),
            TextField::Comment => {
                browser.open_comment_sheet_again();
                browser.type_into(field, text);
            }
            TextField::EditTitle | TextField::EditBody => {
                browser.open_edit_sheet_again();
                browser.type_into(field, text);
            }
            field => browser.type_into(field, text),
        }
        self.settle_issues();
        self.reply(Vec::new());
    }

    /// The text or the labels typed into a filter's field, taken as it is left or Return is pressed.
    pub(crate) fn issue_filter_typed(&mut self, assignee: bool) {
        let fields = &self.issues.fields;
        let choice = if assignee {
            FilterChoice::Assignee(fields.assignee.text.clone())
        } else {
            FilterChoice::Labels(fields.labels.text.clone())
        };
        self.model.issues_mut().choose_filter(choice);
        self.settle_issues();
        self.reply(Vec::new());
    }

    /// Notes that the image drawn under `key`, which stands at `place`, came in or near view, or left it.
    pub(crate) fn issue_image_seen(
        &mut self,
        key: String,
        place: (IssueAt, Said, usize),
        in_view: bool,
    ) {
        if in_view {
            self.issues.in_view.insert(key, place);
        } else {
            self.issues.in_view.remove(&key);
        }
        self.note_issue_media();
    }

    /// Notes which rows of the thread are in view: an image in a row the list let go of went with it, which says
    /// nothing as it goes. Answers whether an image is drawn another way for it.
    pub(crate) fn issue_rows_seen(&mut self, rows: std::ops::Range<usize>) -> bool {
        if self.issues.rows_in_view == rows {
            return false;
        }
        self.issues.rows_in_view = rows;
        self.note_issue_media()
    }

    /// Asks for what the images in view now are: those of another issue, and those a body no longer shows, let go of,
    /// and one put in another's place asked for in its stead. Answers whether that changed what is shown.
    fn note_issue_media(&mut self) -> bool {
        let browser = self.model.issues();
        let shown = browser.selected();
        let detail = shown.as_ref().and_then(|at| browser.detail_of(at));
        // An edit stands in the place of the body, whose images come back with it.
        let body_drawn = browser.edit_written().is_none();
        let near = detail.map(|detail| {
            let places = browser.thread_places(detail);
            let rows = &self.issues.rows_in_view;
            let from = rows.start.saturating_sub(ROWS_NEAR).min(places.len());
            let to = rows.end.saturating_add(ROWS_NEAR).min(places.len());
            places[from..to]
                .iter()
                .filter_map(|place| match place.of(detail) {
                    Some(ThreadItem::Comment(comment)) => Some(comment),
                    _ => None,
                })
                .collect::<Vec<_>>()
        });
        let mut media: Vec<ForgeMedia> = Vec::new();
        let bodies = &self.issues.bodies;
        self.issues.in_view.retain(|_, (at, said, place)| {
            if Some(&*at) != shown.as_ref() {
                return false;
            }
            let source = match said {
                Said::Issue => detail.map(|detail| detail.body.as_str()),
                Said::Comment(id) => near.as_ref().and_then(|near| {
                    near.iter()
                        .find(|comment| comment.id == *id)
                        .map(|comment| comment.body.as_str())
                }),
            };
            let Some(source) = source else {
                return false;
            };
            if (body_drawn || *said != Said::Issue)
                && let Some(one) = body::media_of(at, &bodies.borrow_mut().of(source), *place)
                && !media.contains(&one)
            {
                media.push(one);
            }
            true
        });
        self.show_issue_media(media)
    }

    /// Tells the image cache that `shown` is what is in view, answering whether that is news.
    fn show_issue_media(&mut self, shown: Vec<ForgeMedia>) -> bool {
        if shown == self.issues.shown {
            return false;
        }
        self.issues.shown.clone_from(&shown);
        self.show_forge_media(shown);
        true
    }

    /// What moves of its own accord at the start of a frame: a countdown reading differently, a rate limit run out, a
    /// Remote paired or gone, and a pane that held the keys closing under them. Wakes the window as the next countdown
    /// changes.
    pub(crate) fn poll_issues(&mut self, tx: &mut Tx) -> bool {
        if !self.issues_open() {
            return false;
        }
        let now = self.session_clock.now();
        let browser = self.model.issues();
        let counted = browser
            .countdown_changes_at()
            .is_some_and(|changes_at| changes_at.0 <= now.0);
        self.model.reconcile_issues();
        let browser = self.model.issues_mut();
        browser.tick(now);
        if let Some(changes_at) = browser.countdown_changes_at() {
            tx.wake_after(Duration::from_millis(
                changes_at.0.saturating_sub(now.0).max(1),
            ));
        }
        // With no run there is nobody to ask, and the next reads it all.
        let asked = if self.replier.is_some() {
            self.issues_asks()
        } else {
            Vec::new()
        };
        let moved = !asked.is_empty();
        if moved {
            self.settle_issues();
            self.reply(asked);
        }
        let rescued = self.rescue_issues_focus(tx);
        counted || moved || rescued
    }

    /// Takes the keys off a pane no longer drawn, for the reader, which always is.
    fn rescue_issues_focus(&mut self, tx: &mut Tx) -> bool {
        let sidebar = self.panes.sidebar.is_open() || self.panes.sidebar.is_peeking();
        let aside = self.panes.aside.is_open();
        // What stood open in the Sidebar shuts with it, wherever the keys are.
        self.issues.filters_open &= sidebar;
        self.issues.origins_open &= sidebar;
        let browser = self.model.issues_mut();
        // A picker goes with the pane it stands beside.
        if browser
            .sheet()
            .is_some_and(|sheet| match popovers::part_of(sheet) {
                Some(IssuesFocus::Inbox) => !sidebar,
                Some(IssuesFocus::Inspector) => !aside,
                _ => false,
            })
        {
            browser.sheet_back();
        }
        let gone = match browser.focus() {
            IssuesFocus::Inbox => !sidebar,
            IssuesFocus::Inspector => !aside,
            IssuesFocus::Reader => false,
        };
        if !gone {
            return false;
        }
        browser.set_focus(IssuesFocus::Reader);
        self.issues.fields.search.focused = false;
        if !self.window_covered() {
            tx.focus_when_shown(reader::READER_KEY, false);
        }
        true
    }

    /// Notes which of the browser's parts the keys came to.
    pub(crate) fn issues_part_entered(&mut self, part: IssuesFocus) {
        let browser = self.model.issues_mut();
        if browser.is_open() && browser.focus() != part {
            browser.set_focus(part);
        }
    }

    /// The browser's keys where no field or control took them: Esc steps back, out of a menu, then a search, then the
    /// browser; `r` reads again and `/` searches, where nothing is being typed.
    pub(crate) fn handle_issues_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        if !self.issues_open()
            || !matches!(self.server, crate::whole_window::ServerStanding::Attached)
            || self.overlay_open()
        {
            return false;
        }
        if ev.key == RuneKey::Escape && bare(ev.mods) {
            if !tx.key_repeat() {
                self.step_back_in_issues(tx);
            }
            return true;
        }
        if self.issues_typing(tx) {
            return false;
        }
        let typed = |character: char| {
            bare(ev.mods) && crate::chords::matches(self.platform, ev, Chord::plain(character))
        };
        if typed('r') {
            self.run_issues(IssuesAct::Refresh, tx);
            return true;
        }
        if typed('/') {
            self.panes.open_or_peek_sidebar();
            self.issues.fields.search.focused = true;
            tx.focus_when_shown(inbox::SEARCH_KEY, false);
            return true;
        }
        // The issue is read by the keys that turn a page, wherever in the reader they rest.
        if bare(ev.mods)
            && self.model.issues().focus() == IssuesFocus::Reader
            && let Some(at) = self.model.issues().selected()
        {
            let scroll = reader::scroll_key(&at);
            match ev.key {
                RuneKey::PageUp => tx.scroll_page(scroll, -1),
                RuneKey::PageDown => tx.scroll_page(scroll, 1),
                RuneKey::Home => tx.scroll_to_y(scroll, 0.0),
                RuneKey::End => tx.scroll_to_bottom(scroll),
                _ => return false,
            }
            return true;
        }
        false
    }

    /// Whether a field of the browser's holds the keys.
    fn issues_typing(&self, tx: &Tx) -> bool {
        [
            inbox::SEARCH_KEY,
            inbox::LABELS_KEY,
            inbox::ASSIGNEE_KEY,
            reader::COMMENT_KEY,
            reader::EDIT_TITLE_KEY,
            reader::EDIT_BODY_KEY,
            popovers::QUERY_KEY,
            popovers::VIEW_NAME_KEY,
            create::TITLE_KEY,
            create::BODY_KEY,
        ]
        .iter()
        .any(|field| tx.focus_within(field))
    }

    fn step_back_in_issues(&mut self, tx: &mut Tx) {
        if self.issues.origins_open {
            self.run_issues(IssuesAct::Origins, tx);
        } else if self.model.issues().sheet().is_some_and(popovers::is_one) {
            self.run_issues(IssuesAct::SheetBack, tx);
        } else if self.issues.filters_open {
            self.run_issues(IssuesAct::Filters, tx);
        } else if [
            reader::COMMENT_KEY,
            reader::EDIT_TITLE_KEY,
            reader::EDIT_BODY_KEY,
        ]
        .iter()
        .any(|field| tx.focus_within(field))
        {
            // What was written stands; only the keys leave it.
            tx.focus_when_shown(reader::READER_KEY, false);
        } else if self.model.issues_mut().clear_search() {
            self.settle_issues();
            self.reply(Vec::new());
        } else {
            self.run_issues(IssuesAct::Close, tx);
        }
    }

    /// What the window reads of `browser` that a view needs whole.
    pub(crate) fn browsed(&self) -> &IssuesBrowser {
        self.model.issues()
    }
}
