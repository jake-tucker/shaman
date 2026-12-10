//! The views the inbox is turned between — the built-in presets, then the
//! Saved Views this machine's Server keeps, which every Client and Peer of it
//! reads — and the sheet they are applied, kept, renamed and removed in.

use shaman_protocol::{IssueSavedView, IssueSavedViewInput, Outlook};

use super::{
    InboxFilter, IssueFailure, IssuesBrowser, IssuesRequest, IssuesResponse, IssuesSheet, Pending,
    Preset, ViewId, ViewReading, plain,
};
use crate::status::StatusRole;

/// What is said of a change to the Saved Views while another is under way.
const VIEWS_BUSY: &str =
    "Another change to your saved views isn't finished yet — try again once it is";

/// The views, and what is being asked of the Saved ones.
#[derive(Clone, Debug, Default)]
pub(super) struct Views {
    saved: Vec<IssueSavedView>,
    active: ViewId,
    reading: Option<u64>,
    failure: Option<String>,
    /// The change to them under way, and what it is.
    changing: Option<(u64, ViewChange)>,
    /// The last ask made when a change to them was answered.
    written_through: u64,
}

impl Views {
    /// Lets go of what was being read, its answer lost.
    pub(super) fn forget_owed(&mut self) {
        self.reading = None;
    }
}

#[derive(Clone, Debug)]
enum ViewChange {
    Add,
    Rename(String),
    /// The filters it keeps, replaced by those shown.
    Refilter(String),
    Remove(String),
}

/// The views sheet.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ViewsSheet {
    pub cursor: usize,
    /// A name being typed, where one is.
    pub naming: Option<Naming>,
    /// The Saved View whose removal was asked once, and is asked again.
    pub removing: Option<String>,
    pub failure: Option<String>,
}

/// A view being named.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Naming {
    /// The Saved View renamed, and none for the filters shown being kept as
    /// a new one.
    pub view: Option<String>,
    pub name: String,
    pub saving: bool,
}

/// One row of the views sheet.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewRow {
    pub view: ViewReading,
    pub focused: bool,
    /// What removing it asks, where it was asked once.
    pub confirming: Option<String>,
}

impl IssuesBrowser {
    /// Every view offered: the presets, then the Saved Views in the order
    /// they were made.
    pub fn views(&self) -> Vec<ViewReading> {
        let views = &self.views;
        Preset::ALL
            .into_iter()
            .map(|preset| (ViewId::Preset(preset), preset.label().to_owned()))
            .chain(
                views
                    .saved
                    .iter()
                    .map(|view| (ViewId::Saved(view.id.clone()), plain::one_line(&view.name))),
            )
            .map(|(id, name)| ViewReading {
                active: id == views.active,
                id,
                name,
            })
            .collect()
    }

    /// The view the inbox was last turned to, by name, and whether its
    /// filters were changed since.
    pub fn view_label(&self) -> (String, bool) {
        let name = self
            .views()
            .into_iter()
            .find(|view| view.active)
            .map_or_else(|| Preset::default().label().to_owned(), |view| view.name);
        let changed = self
            .filter_of(&self.views.active)
            .is_none_or(|filter| filter != self.filter);
        (name, changed)
    }

    fn filter_of(&self, view: &ViewId) -> Option<InboxFilter> {
        match view {
            ViewId::Preset(preset) => Some(preset.filter()),
            ViewId::Saved(id) => self
                .views
                .saved
                .iter()
                .find(|view| view.id == *id)
                .map(InboxFilter::of_view),
        }
    }

    /// Turns the inbox to `view`.
    pub fn apply_view(&mut self, view: &ViewId) {
        if let Some(filter) = self.filter_of(view) {
            self.views.active = view.clone();
            self.search = None;
            self.notice = None;
            self.set_filter(filter);
        }
    }

    pub fn next_view(&mut self) {
        self.turn_view(1);
    }

    pub fn previous_view(&mut self) {
        self.turn_view(-1);
    }

    fn turn_view(&mut self, by: isize) {
        let views = self.views();
        let at = views.iter().position(|view| view.active).unwrap_or(0);
        let next = (at as isize + by).rem_euclid(views.len() as isize) as usize;
        self.apply_view(&views[next].id);
    }

    pub(super) fn read_views(&mut self) {
        let id = self.ask(&Outlook::Local, Pending::Views, IssuesRequest::SavedViews);
        self.views.reading = Some(id);
    }

    pub(super) fn take_views(&mut self, id: u64, result: Result<IssuesResponse, IssueFailure>) {
        if self.views.reading != Some(id) {
            return;
        }
        self.views.reading = None;
        if self.views.written_through >= id {
            self.read_views();
            return;
        }
        match answered!(result, SavedViews) {
            Ok(read) => {
                self.views.saved = read.views;
                self.views.failure = None;
                self.leave_missing_view();
            }
            Err(failure) => {
                self.views.failure = Some(format!(
                    "Couldn't read your saved views: {}",
                    failure.message
                ));
            }
        }
    }

    /// Leaves a Saved View since removed for the default one, its filters
    /// standing.
    fn leave_missing_view(&mut self) {
        if self.filter_of(&self.views.active).is_none() {
            self.views.active = ViewId::default();
        }
    }

    /// Why the Saved Views are not all listed, where they could not be read.
    pub fn views_problem(&self) -> Option<&str> {
        self.views.failure.as_deref()
    }

    /// Opens the views, focus on the one shown.
    pub fn open_views_sheet(&mut self) {
        self.opening = None;
        self.notice = None;
        self.set_aside_writing();
        self.sheet = Some(IssuesSheet::Views(ViewsSheet {
            cursor: self
                .views()
                .iter()
                .position(|view| view.active)
                .unwrap_or(0),
            ..ViewsSheet::default()
        }));
    }

    /// The views sheet's rows.
    pub fn view_rows(&self) -> Vec<ViewRow> {
        let Some(IssuesSheet::Views(sheet)) = &self.sheet else {
            return Vec::new();
        };
        let views = self.views();
        let focused = sheet.cursor.min(views.len() - 1);
        views
            .into_iter()
            .enumerate()
            .map(|(place, view)| ViewRow {
                focused: place == focused,
                confirming:
                    matches!(&view.id, ViewId::Saved(id) if sheet.removing.as_ref() == Some(id))
                        .then(|| format!("Remove {}? Press d again to confirm", view.name)),
                view,
            })
            .collect()
    }

    fn focused_saved_view(&self) -> Option<IssueSavedView> {
        let row = self.view_rows().into_iter().find(|row| row.focused)?;
        match row.view.id {
            ViewId::Saved(id) => self.views.saved.iter().find(|view| view.id == id).cloned(),
            ViewId::Preset(_) => None,
        }
    }

    /// Begins naming the filters shown, to keep them as a Saved View.
    pub fn name_new_view(&mut self) {
        self.begin_naming(Naming {
            view: None,
            name: String::new(),
            saving: false,
        });
    }

    /// Begins renaming the Saved View focused, saying so where a preset is.
    pub fn rename_view(&mut self) {
        match self.focused_saved_view() {
            Some(view) => self.begin_naming(Naming {
                view: Some(view.id),
                name: plain::one_line(&view.name),
                saving: false,
            }),
            None => self.refuse_view("Only a saved view can be renamed"),
        }
    }

    fn begin_naming(&mut self, naming: Naming) {
        if let Some(IssuesSheet::Views(sheet)) = &mut self.sheet {
            sheet.naming = Some(naming);
            sheet.removing = None;
            sheet.failure = None;
        }
    }

    fn refuse_view(&mut self, why: &str) {
        if let Some(IssuesSheet::Views(sheet)) = &mut self.sheet {
            sheet.removing = None;
            sheet.failure = Some(why.to_owned());
        }
    }

    /// Removes the Saved View focused, once asked twice.
    pub fn remove_view(&mut self) {
        let Some(view) = self.focused_saved_view() else {
            self.refuse_view("Only a saved view can be removed");
            return;
        };
        let Some(IssuesSheet::Views(sheet)) = &mut self.sheet else {
            return;
        };
        sheet.failure = None;
        if sheet.removing.as_ref() != Some(&view.id) {
            sheet.removing = Some(view.id);
            return;
        }
        sheet.removing = None;
        let request = IssuesRequest::RemoveView {
            view_id: view.id.clone(),
        };
        if let Err(why) = self.change_views(ViewChange::Remove(view.id), request) {
            self.refuse_view(why);
        }
    }

    /// Has the Saved View shown keep the filters now shown, its name as it
    /// was.
    pub fn refilter_view(&mut self) {
        let ViewId::Saved(id) = &self.views.active else {
            self.refuse_view("Only a saved view can be updated");
            return;
        };
        let Some(view) = self.views.saved.iter().find(|view| view.id == *id) else {
            return;
        };
        let request = IssuesRequest::ReplaceView {
            view_id: id.clone(),
            input: self.filter.as_view(&view.name),
        };
        if let Err(why) = self.change_views(ViewChange::Refilter(id.clone()), request) {
            self.refuse_view(why);
        }
    }

    /// Whether the view shown is a Saved one whose filters were changed
    /// since, which [`Self::refilter_view`] has it keep.
    pub fn may_refilter_view(&self) -> bool {
        matches!(self.views.active, ViewId::Saved(_)) && self.view_label().1
    }

    /// Takes back a removal asked once.
    pub fn keep_view(&mut self) {
        if let Some(IssuesSheet::Views(sheet)) = &mut self.sheet {
            sheet.removing = None;
        }
    }

    /// Keeps the name typed.
    pub(super) fn confirm_view_name(&mut self) {
        let Some(IssuesSheet::Views(ViewsSheet {
            naming: Some(naming),
            ..
        })) = &self.sheet
        else {
            return;
        };
        if naming.saving {
            return;
        }
        let name = plain::one_line(&naming.name);
        if name.is_empty() {
            self.refuse_view("A view needs a name");
            return;
        }
        let (change, request) = match &naming.view {
            None => (
                ViewChange::Add,
                IssuesRequest::AddView(self.filter.as_view(&name)),
            ),
            Some(id) => {
                // What the view keeps beside its name is as the Server last
                // said it, whatever filters are now shown.
                let Some(view) = self.views.saved.iter().find(|view| view.id == *id) else {
                    self.refuse_view("That view is no longer saved");
                    return;
                };
                (
                    ViewChange::Rename(id.clone()),
                    IssuesRequest::ReplaceView {
                        view_id: id.clone(),
                        input: IssueSavedViewInput {
                            name,
                            filter: view.filter.clone(),
                            hide_workspaces: view.hide_workspaces.clone(),
                        },
                    },
                )
            }
        };
        match self.change_views(change, request) {
            Ok(()) => {
                if let Some(IssuesSheet::Views(sheet)) = &mut self.sheet {
                    sheet.failure = None;
                    if let Some(naming) = &mut sheet.naming {
                        naming.saving = true;
                    }
                }
            }
            Err(why) => self.refuse_view(why),
        }
    }

    fn change_views(
        &mut self,
        change: ViewChange,
        request: IssuesRequest,
    ) -> Result<(), &'static str> {
        if self.views.changing.is_some() {
            return Err(VIEWS_BUSY);
        }
        let id = self.ask(&Outlook::Local, Pending::View, request);
        self.views.changing = Some((id, change));
        Ok(())
    }

    /// Whether a change to the Saved Views is under way.
    pub fn is_changing_views(&self) -> bool {
        self.views.changing.is_some()
    }

    pub(super) fn take_view(&mut self, id: u64, result: Result<IssuesResponse, IssueFailure>) {
        let Some((_, change)) = self
            .views
            .changing
            .take_if(|(under_way, _)| *under_way == id)
        else {
            return;
        };
        self.views.written_through = self.asked;
        let failure = match (&change, result) {
            (ViewChange::Add, Ok(IssuesResponse::SavedView(view))) => {
                self.views.active = ViewId::Saved(view.id.clone());
                self.views.saved.push(*view);
                None
            }
            (
                ViewChange::Rename(renamed) | ViewChange::Refilter(renamed),
                Ok(IssuesResponse::SavedView(view)),
            ) => {
                if let Some(held) = self.views.saved.iter_mut().find(|held| held.id == *renamed) {
                    *held = *view;
                }
                None
            }
            (ViewChange::Remove(removed), Ok(IssuesResponse::ViewRemoved)) => {
                self.views.saved.retain(|view| view.id != *removed);
                self.leave_missing_view();
                None
            }
            (_, Ok(_)) => Some("the server answered something else".to_owned()),
            (_, Err(failure)) => Some(failure.message),
        };
        let why = failure.map(|failure| {
            format!(
                "Couldn't {}: {failure}",
                match change {
                    ViewChange::Add => "save the view",
                    ViewChange::Rename(_) => "rename the view",
                    ViewChange::Refilter(_) => "update the view",
                    ViewChange::Remove(_) => "remove the view",
                }
            )
        });
        if why.is_some() {
            // What became of it is read, since it may have been made.
            self.read_views();
        }
        match &mut self.sheet {
            Some(IssuesSheet::Views(sheet)) => {
                // Only a name waiting on this answer is done with.
                if let Some(naming) = &mut sheet.naming
                    && naming.saving
                {
                    naming.saving = false;
                    if why.is_none() {
                        sheet.naming = None;
                    }
                }
                sheet.failure = why;
            }
            _ => {
                if let Some(why) = why {
                    self.say(why, StatusRole::Error);
                }
            }
        }
    }
}
