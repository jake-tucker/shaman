//! A Session's work on pull requests in the window: what it links and how each pull request is watched, the stacked
//! git actions on its Worktree's branch, and the checking out of a pull request a Session is then begun on.
//!
//! What any of it means is the shared model's ([`PullRequestWork`], the TUI's too, ADR-0084): which one of its sheets
//! stands open, what each holds and what each act asks. The window draws the sheets where a pointer expects them. The
//! band's trailing end holds what the open Session links and what its branch most wants done ([`band`]); its links
//! drop from there in a popover ([`links`]); the git actions ([`actions`]) and a pull request being checked out
//! ([`checkout`]) are dialogs over the window. The Aside holds none of it.
//!
//! All a reader does here is a [`WorkAct`], whichever of a key or a press asks it, and goes through
//! [`Window::run_work`]; what opens a sheet is a Semantic Command. The window itself holds the text of each field as it
//! is edited, whether the band's menu is open, and which plan of a git action stands on the screen whole: a git action
//! leaves the machine and nothing undoes it, so the model begins none whose plan its reader was not shown, and is told
//! of a plan only once Rune has drawn all of it with nothing over it ([`Window::plan_seen`]).

use std::rc::Rc;
use std::time::Duration;

use rune::{TextEdit, Tx};
use shaman_client_model::commands::SemanticCommandId;
use shaman_client_model::forge_guidance::GuidanceAction;
use shaman_client_model::pull_request_work::{
    ActionPlan, CheckoutDestination, LandInCheckout, LinkAct, LinkKey, WorkAnswer, WorkField,
    WorkOutcome, WorkSheet,
};
use shaman_client_runtime::RuntimeRequest;
use shaman_protocol::{GitStackedAction, PullRequestRef, PullRequestWatchUntil};

use crate::run::Ask;
use crate::whole_window::ServerStanding;
use crate::window::Window;

pub(crate) mod actions;
pub(crate) mod band;
pub(crate) mod checkout;
pub(crate) mod links;
pub(crate) mod parts;
#[cfg(test)]
mod tests;
pub(crate) mod watches;

/// What a reader may do in the sheets.
#[derive(Clone, Debug)]
pub(crate) enum WorkAct {
    /// Shuts the sheet: what is under way goes on, and what was written is kept.
    Close,
    /// Steps back from the field taking what to link.
    Back,
    /// Carries out what the sheet is for.
    Submit,
    Link(LinkKey, LinkAct),
    OpenWatch(String),
    StopWatch(String),
    RefreshWatches,
    /// Watches a pull request until this.
    Until(PullRequestRef, PullRequestWatchUntil),
    AddLink,
    /// Turns the field to the other kind of link.
    LinkKind,
    Action(GitStackedAction),
    FeatureBranch,
    Draft,
    /// Commits only the files chosen, or everything changed.
    Files,
    File(String),
    WriteAgain,
    /// Has a git action under way stop.
    Stop,
    Retry,
    SetOutAgain,
    OpenCreated,
    /// Merges into this branch.
    Base(String),
    Destination(CheckoutDestination),
    Guidance(GuidanceAction),
}

/// A plan of a git action as it is drawn, numbered apart from every other: what is drawn of it, and what was measured
/// and seen of that, is told by its number.
pub(crate) struct DrawnPlan {
    pub(crate) number: u64,
    pub(crate) plan: ActionPlan,
}

/// What the window holds of the work beside the shared model's state.
#[derive(Default)]
pub(crate) struct PrView {
    /// Whether the menu of git actions stands open in the band.
    pub(crate) menu_open: bool,
    pub(crate) fields: Fields,
    /// Whether what is to be linked was asked for outside the list of links, which is then not stepped back to.
    link_alone: bool,
    /// What the git action set out, or the one to be tried again, would do as it stands.
    pub(crate) plan: Option<Rc<DrawnPlan>>,
    /// How many plans have been drawn.
    plans: u64,
    /// Where the band last laid out its header and the work beside it.
    pub(crate) span: band::Span,
    /// The number of the plan the screen shows whole now.
    seen: Option<u64>,
    /// How tall the dialog of git actions needs its foot to stand, for the plan and the width it was measured at.
    pub(crate) foot: Option<(u64, f32, f32)>,
    /// Whether another window has the reader's keys, and whether this one is off the screen: a plan is shown to nobody
    /// then.
    pub(crate) inactive: bool,
    occluded: bool,
    /// Whether the window is drawn as one with no room for a plan, for a scene of a size others share.
    #[cfg(any(test, debug_assertions))]
    pub(crate) small_preview: bool,
}

/// Each field's text as the reader edits it, with its caret: handed to the model on each edit, and taken from it
/// wherever the two differ, so a field never shows what would not be sent.
#[derive(Default)]
pub(crate) struct Fields {
    pub(crate) link: TextEdit,
    pub(crate) checkout: TextEdit,
    pub(crate) message: TextEdit,
    pub(crate) title: TextEdit,
    pub(crate) body: TextEdit,
    pub(crate) base: TextEdit,
}

impl Fields {
    pub(crate) fn of(&mut self, field: WorkField) -> &mut TextEdit {
        match field {
            WorkField::LinkReference => &mut self.link,
            WorkField::CheckoutReference => &mut self.checkout,
            WorkField::CommitMessage => &mut self.message,
            WorkField::PullRequestTitle => &mut self.title,
            WorkField::PullRequestBody => &mut self.body,
            WorkField::BaseBranch => &mut self.base,
        }
    }

    fn hold(&mut self, field: WorkField, text: &str) {
        let edit = self.of(field);
        if edit.text != text {
            crate::pickers::sync_edit(edit, text);
        }
    }
}

/// A handler doing `act`.
pub(crate) fn does(act: WorkAct) -> impl Fn(&mut Window, &mut Tx) + Clone + 'static {
    move |window: &mut Window, tx: &mut Tx| window.run_work(act.clone(), tx)
}

/// A handler invoking the command `id`.
pub(crate) fn invokes(id: SemanticCommandId) -> impl Fn(&mut Window, &mut Tx) + Clone + 'static {
    move |window: &mut Window, tx: &mut Tx| {
        if !tx.key_repeat() {
            window.run_command(id, tx);
        }
    }
}

impl Window {
    /// Whether anything of the work's stands over the window, taking what is pressed outside it.
    pub(crate) fn work_open(&self) -> bool {
        self.model.work().is_open() || self.pr.menu_open
    }

    /// What the work asks of the Servers, for whichever reply the window makes next to carry.
    pub(crate) fn work_asks(&mut self) -> Vec<Ask> {
        self.settle_work();
        self.model
            .take_work_asks()
            .into_iter()
            .map(|ask| Ask::Runtime(RuntimeRequest::Work(Box::new(ask))))
            .collect()
    }

    /// Tells the model the plan standing on the screen whole, the time, and where the reader stands; and has each field
    /// hold what the model does.
    pub(crate) fn settle_work(&mut self) {
        let now = self.session_clock.now();
        self.note_plan();
        self.model.settle_work(now);
        self.hold_plan();
        self.sync_work_fields();
    }

    /// Holds the plan of the git action as it now stands, numbered anew where it differs from the one held.
    fn hold_plan(&mut self) {
        // What was drawn of one is gone with the dialog, or with the whole view it stood in.
        if !self.git_actions_drawn() {
            self.pr.seen = None;
        }
        let plan = self.model.work().action_plan();
        if self.pr.plan.as_ref().map(|held| &held.plan) == plan.as_ref() {
            return;
        }
        self.pr.plan = plan.map(|plan| {
            self.pr.plans += 1;
            Rc::new(DrawnPlan {
                number: self.pr.plans,
                plan,
            })
        });
    }

    /// Tells the model of the plan on the screen, where that is still what would be done and nothing stands over it.
    /// It is told again however often it is asked: what was shown stops counting whenever its reader is asked to look
    /// again.
    fn note_plan(&mut self) {
        self.hold_plan();
        // Where another is to be drawn, it says so once it is.
        let Some(held) = self
            .pr
            .plan
            .clone()
            .filter(|held| self.pr.seen == Some(held.number))
        else {
            return;
        };
        // All of the foot it stands in is to have been measured to fit, what carries it out among it.
        if self.git_actions_uncovered() && actions::has_room(self, held.number) == Some(true) {
            let now = self.session_clock.now();
            self.model
                .work_mut()
                .note_plan_shown(held.plan.clone(), now);
        }
    }

    /// Whether the dialog of git actions is drawn, whatever stands over it.
    fn git_actions_drawn(&self) -> bool {
        matches!(self.server, ServerStanding::Attached)
            && !self.onboarding.is_open()
            && matches!(self.model.work().sheet(), Some(WorkSheet::Actions(_)))
    }

    /// Whether the dialog of git actions stands open with nothing over it, in a window its reader is looking at.
    fn git_actions_uncovered(&self) -> bool {
        self.git_actions_drawn()
            && !self.overlay_beside_work_open()
            && !self.has_open_menu()
            && !self.pr.menu_open
            && !self.pr.inactive
            && !self.pr.occluded
    }

    /// Rune drew all of the plan numbered `number` on the screen, or only some of it.
    pub(crate) fn plan_seen(&mut self, number: u64, whole: bool, tx: &mut Tx) {
        self.pr.occluded = !tx.window_visible();
        // The foot it stands in is laid out for it, and says its size again only where that differs.
        if let Some((of, ..)) = &mut self.pr.foot {
            *of = number;
        }
        if whole {
            self.pr.seen = Some(number);
            self.note_plan();
        } else if self.pr.seen == Some(number) {
            self.pr.seen = None;
        }
    }

    /// Makes way for a sheet of the work's, which is of the Session or the Landing: whatever stood over them is left.
    fn make_way_for_work(&mut self) {
        self.close_metrics_quietly();
        self.close_issues_quietly();
        self.leave_aside();
        self.model.close_subagent_picker();
        if self.has_picker_open() {
            self.close_pickers_and_focus_composer();
        }
        self.sidebar.choosing_scope = false;
        self.sidebar.menu = None;
        self.sidebar.unreachable_menu = None;
        self.sidebar.search.focused = false;
        self.queue.focused = false;
        self.composer.focused = false;
        self.model.clear_composer_line();
        self.pr.menu_open = false;
        self.pr.link_alone = false;
        self.pr.seen = None;
        self.pr.foot = None;
        self.settle_work();
    }

    /// Opens the links of the open Session, or shuts them.
    pub(crate) fn toggle_links(&mut self, tx: &mut Tx) {
        if matches!(self.model.work().sheet(), Some(WorkSheet::Links(_))) {
            return self.run_work(WorkAct::Close, tx);
        }
        self.make_way_for_work();
        self.model.open_links_sheet();
        self.work_opened();
    }

    /// Opens the field taking what to link to the open Session.
    pub(crate) fn open_link_form(&mut self) {
        self.make_way_for_work();
        self.model.open_links_sheet();
        self.model.work_mut().open_link_form();
        self.pr.link_alone = true;
        self.pr.fields.link.focused = true;
        self.work_opened();
    }

    /// Opens the git actions on `preset`; with none, on what the branch most wants, or shuts them.
    pub(crate) fn toggle_git_actions(&mut self, preset: Option<GitStackedAction>, tx: &mut Tx) {
        if preset.is_none() && matches!(self.model.work().sheet(), Some(WorkSheet::Actions(_))) {
            return self.run_work(WorkAct::Close, tx);
        }
        self.open_git_actions(preset);
    }

    /// Opens the git actions on `preset`, or else on what the branch most wants.
    pub(crate) fn open_git_actions(&mut self, preset: Option<GitStackedAction>) {
        self.make_way_for_work();
        self.model.open_git_actions(preset);
        self.work_opened();
    }

    /// Opens the checking out of a pull request, the one `reference` names found at once.
    pub(crate) fn open_pull_request_checkout(&mut self, reference: Option<String>) {
        self.make_way_for_work();
        self.model.open_pull_request_checkout(reference);
        self.pr.fields.checkout.focused = true;
        self.work_opened();
    }

    pub(crate) fn open_watches(&mut self) {
        self.make_way_for_work();
        self.model.open_watches();
        self.work_opened();
    }

    /// Watch the session's pull request or a run named by URL.
    pub(crate) fn watch_from_command(&mut self, argument: Option<&str>) -> bool {
        self.settle_work();
        let asked = self.model.watch_from_command(argument);
        self.reply(Vec::new());
        asked
    }

    /// Watches the open Session's pull request no more, or lists them where it watches several.
    pub(crate) fn unwatch_pull_request(&mut self) -> bool {
        self.settle_work();
        let asked = self.model.unwatch_pull_request();
        if self.model.work().is_open() {
            self.composer.focused = false;
        }
        self.reply(Vec::new());
        asked
    }

    /// What was asked for opened, or was refused with why, which the composer's line says.
    fn work_opened(&mut self) {
        self.sync_work_fields();
        if !self.model.work().is_open() {
            self.composer.focused = !self.model.has_open_intervention();
        }
        self.reply(Vec::new());
    }

    /// Shuts whatever of the work's stands open, the keys left to whoever shuts it.
    pub(crate) fn close_work_quietly(&mut self) {
        self.model.work_mut().close();
        self.pr.menu_open = false;
        self.pr.seen = None;
    }

    /// Does `act`. What it asks of a Server goes out at once. A key held down does nothing again.
    pub(crate) fn run_work(&mut self, act: WorkAct, tx: &mut Tx) {
        if tx.key_repeat() || !self.model.work().is_open() {
            return;
        }
        self.pr.occluded = !tx.window_visible();
        self.settle_work();
        // Nothing is carried out that the window says it has no room to show.
        if matches!(act, WorkAct::Submit | WorkAct::Retry)
            && let Some(held) = &self.pr.plan
            && actions::has_room(self, held.number) == Some(false)
        {
            return;
        }
        let outcome = self.do_work(act, tx);
        self.after_work(outcome, tx);
        self.settle_work();
        self.reply(Vec::new());
    }

    fn do_work(&mut self, act: WorkAct, tx: &mut Tx) -> WorkOutcome {
        let links = self.model.shown_links();
        let alone = self.pr.link_alone;
        let work = self.model.work_mut();
        match act {
            WorkAct::Close => work.close(),
            WorkAct::Back if alone => work.close(),
            WorkAct::Back => work.step_back(),
            WorkAct::Submit => match (work.sheet(), &links) {
                (Some(WorkSheet::Links(sheet)), Some(links)) if sheet.form.is_some() => {
                    work.submit_link(links);
                }
                (Some(WorkSheet::Actions(_)), _) => return work.activate_actions(),
                (Some(WorkSheet::CheckOut(_)), _) => work.activate_checkout(),
                _ => {}
            },
            WorkAct::OpenWatch(id) => {
                if work.focus_watch(&id) {
                    return work.open_selected_watch();
                }
            }
            WorkAct::StopWatch(id) => {
                if work.focus_watch(&id) {
                    work.stop_selected_watch();
                }
            }
            WorkAct::RefreshWatches => work.refresh_watches(),
            WorkAct::Link(key, act) => {
                if let Some(links) = &links {
                    work.focus_link(Some(key));
                    return work.act_on_link(links, act);
                }
            }
            WorkAct::Until(pull_request, until) => {
                let watched = links.as_ref().and_then(|links| {
                    let link = links
                        .pull_requests
                        .iter()
                        .find(|link| link.pull_request == pull_request)?;
                    Some((links, link.watch?.until))
                });
                if let Some((links, now)) = watched
                    && now != until
                {
                    work.watch(links, &pull_request, Some(until));
                }
            }
            WorkAct::AddLink => {
                work.open_link_form();
                self.pr.link_alone = false;
                self.pr.fields.link.focused = true;
            }
            WorkAct::LinkKind => {
                work.switch_link_kind();
                self.pr.fields.link.focused = true;
                tx.focus_when_shown(links::REFERENCE_KEY, false);
            }
            WorkAct::Action(action) => work.choose_action(action),
            WorkAct::FeatureBranch => work.toggle_feature_branch(),
            WorkAct::Draft => work.toggle_draft(),
            WorkAct::Files => work.toggle_files(),
            WorkAct::File(path) => work.toggle_file(Some(&path)),
            WorkAct::WriteAgain => work.write_copy_again(),
            WorkAct::Stop => work.cancel_action(),
            WorkAct::Retry => work.retry_action(),
            WorkAct::SetOutAgain => work.set_out_again(),
            WorkAct::OpenCreated => return work.open_created(),
            WorkAct::Base(branch) => {
                work.take_base(Some(branch));
                work.finish_editing();
            }
            WorkAct::Destination(destination) => work.choose_destination(destination),
            WorkAct::Guidance(action) => {
                work.close();
                self.run_command(action.command(), tx);
            }
        }
        WorkOutcome::Nothing
    }

    /// Takes what one of the work's asks came to.
    pub(crate) fn take_work(&mut self, answer: WorkAnswer, tx: &mut Tx) {
        self.settle_work();
        let was_open = self.model.work().is_open();
        let outcome = self.model.take_work_answer(answer);
        if was_open {
            self.after_work(outcome, tx);
        } else if outcome != WorkOutcome::Nothing {
            self.carry_out_work(outcome, tx);
        }
        self.settle_work();
    }

    /// What an act, or an answer, with a sheet open left: the keys go back to the main view where it was shut.
    fn after_work(&mut self, outcome: WorkOutcome, tx: &mut Tx) {
        // What was linked stands in the list, whatever it was asked for from.
        if let Some(WorkSheet::Links(sheet)) = self.model.work().sheet()
            && sheet.form.is_none()
        {
            self.pr.link_alone = false;
        }
        let shut = !self.model.work().is_open();
        if shut {
            self.pr.seen = None;
        }
        if outcome != WorkOutcome::Nothing {
            self.carry_out_work(outcome, tx);
        } else if shut && !self.overlay_open() {
            self.focus_main_foot(tx);
        }
    }

    fn carry_out_work(&mut self, outcome: WorkOutcome, tx: &mut Tx) {
        match outcome {
            WorkOutcome::Nothing => {}
            WorkOutcome::OpenLink(url) => self.services.links.open(tx, &url),
            WorkOutcome::OpenIssue(at) => {
                self.close_work_quietly();
                self.open_issues(tx);
                self.model.issues_mut().show_issue(at);
                self.settle_issues();
                tx.focus_when_shown(crate::issues::reader::READER_KEY, false);
            }
            WorkOutcome::Land(land) => {
                let LandInCheckout {
                    origin,
                    workspace,
                    request,
                } = *land;
                if origin != *self.model.outlook() {
                    self.turn_outlook(origin);
                }
                self.land_in_chosen_workspace(workspace, request);
                self.focus_main_foot(tx);
            }
        }
    }

    /// Hands the model `field` as it now reads.
    pub(crate) fn work_field_edited(&mut self, field: WorkField) {
        self.settle_time();
        let text = self.pr.fields.of(field).text.clone();
        let work = self.model.work_mut();
        if !matches!(
            field,
            WorkField::LinkReference | WorkField::CheckoutReference
        ) {
            work.edit_field(field);
        }
        if work.text_field().is_some_and(|(open, _)| open == field) {
            work.set_text(text);
        }
        work.finish_editing();
        self.settle_work();
        self.reply(Vec::new());
    }

    /// Tells the model what is on the screen and the time, its fields left as they are: one has just been typed in.
    fn settle_time(&mut self) {
        let now = self.session_clock.now();
        self.note_plan();
        self.model.settle_work(now);
        self.hold_plan();
    }

    /// Has each field hold what the model does.
    fn sync_work_fields(&mut self) {
        let work = self.model.work();
        let fields = &mut self.pr.fields;
        match work.sheet() {
            Some(WorkSheet::Watches(_)) => {}
            Some(WorkSheet::Links(sheet)) => {
                let written = sheet.form.as_ref().map_or("", |form| &form.reference);
                fields.hold(WorkField::LinkReference, written);
            }
            Some(WorkSheet::CheckOut(sheet)) => {
                fields.hold(WorkField::CheckoutReference, sheet.reference());
            }
            Some(WorkSheet::Actions(_)) => {
                let Some(reading) = work.actions_reading() else {
                    return;
                };
                fields.hold(WorkField::BaseBranch, reading.written_base);
                if let Some((message, _)) = &reading.message {
                    fields.hold(WorkField::CommitMessage, message.text);
                }
                if let Some((title, body, _)) = &reading.pull_request {
                    fields.hold(WorkField::PullRequestTitle, title.text);
                    fields.hold(WorkField::PullRequestBody, body.text);
                }
            }
            None => {}
        }
    }

    /// What moves of its own accord at the start of a frame: an age read differently, checks due to be read again, a
    /// sheet whose Session or Worktree was left. Wakes the window as the next of them is due, while a sheet is open
    /// alone.
    pub(crate) fn poll_work(&mut self, tx: &mut Tx) -> bool {
        // Read each time rather than kept by what is heard of it, which could leave the window taken for hidden for good.
        self.pr.occluded = !tx.window_visible();
        if !matches!(self.server, ServerStanding::Attached) {
            // The whole view was replaced, the dialog and the plan in it too.
            self.pr.seen = None;
            return false;
        }
        let was_open = self.model.work().is_open();
        let now = self.session_clock.now();
        let due = |window: &Window| {
            let work = window.model.work();
            work.is_open()
                .then(|| work.changes_at(window.model.shown_links().as_ref()))
                .flatten()
        };
        let passed = due(self).is_some_and(|due| due <= now);
        // With no run there is nobody to ask, and the next asks it all.
        let asks = if self.replier.is_some() {
            let mut asks = self.work_asks();
            asks.extend(self.issues_asks());
            asks
        } else {
            self.settle_work();
            Vec::new()
        };
        let asked = !asks.is_empty();
        if asked {
            self.reply(asks);
        }
        let shut = was_open && !self.model.work().is_open();
        if shut {
            self.pr.seen = None;
            if !self.overlay_open() {
                self.focus_main_foot(tx);
            }
        }
        if let Some(due) = due(self) {
            tx.wake_after(Duration::from_millis(due.0.saturating_sub(now.0).max(1)));
        }
        passed || asked || shut
    }
}

/// The keys a dialog of the work's answers to wherever in it they rest: Esc does `back`, and ⌘Return (Ctrl+Return off
/// a Mac) carries out what the dialog is for.
fn sheet_key(window: &mut Window, ev: &rune::KeyEvent, tx: &mut Tx, back: WorkAct) -> bool {
    if ev.key == rune::Key::Escape && crate::composer::bare(ev.mods) {
        window.run_work(back, tx);
        return true;
    }
    if crate::issues::popovers::sends(window, ev) {
        window.run_work(WorkAct::Submit, tx);
        return true;
    }
    false
}
