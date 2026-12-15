//! Filing an issue, in two steps: where, and from which of its repository's
//! templates; then what it says. A fork that takes no issues is offered and
//! refused, and a place its repository sends people instead opens in a
//! browser.

use shaman_protocol::{
    CreateIssueRequest, IssueCandidatesRequest, IssueExternalTemplate, IssueLabel, IssueScopeRef,
    IssueTemplate, IssueTemplates, IssueTemplatesRequest, Outlook, SessionReference,
};

use super::{
    ChoicesSheet, IssueAt, IssueFailure, IssuesBrowser, IssuesFocus, IssuesOutcome, IssuesRequest,
    IssuesResponse, IssuesSheet, Pending, PickerKind, TextField, canonical_scope, plain, sheets,
};
use crate::{checkouts_and_paths::workspace_name, status::StatusRole};

/// The choice of filing an issue from no template.
const BLANK_ISSUE: &str = "Blank issue";

/// Where an issue may be filed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateTarget {
    pub origin: Outlook,
    pub scope: IssueScopeRef,
    /// The Workspace it belongs to, by name.
    pub workspace: String,
    /// Whether its repository takes issues, as far as is known.
    pub enabled: bool,
}

/// The top-level Session open behind the browser, which an issue filed may
/// be linked to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveSession {
    pub session: SessionReference,
    pub title: String,
}

/// Which step of filing an issue stands.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CreateStep {
    /// Where, and from which template.
    Template,
    /// What it says.
    Form,
}

/// Which field of the form focus stands on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CreateField {
    #[default]
    Title,
    Body,
    Labels,
    Assignees,
    /// Whether it is linked to the Session open behind the browser.
    Link,
}

/// One row of the first step's templates.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TemplateRow {
    Template(IssueTemplate),
    /// Somewhere else to go instead, opened in a browser.
    External(IssueExternalTemplate),
    Blank,
}

impl TemplateRow {
    pub fn name(&self) -> String {
        match self {
            Self::Template(template) => plain::one_line(&template.name),
            Self::External(external) => plain::one_line(&external.name),
            Self::Blank => BLANK_ISSUE.to_owned(),
        }
    }

    pub fn about(&self) -> String {
        match self {
            Self::Template(template) => plain::one_line(&template.about),
            Self::External(external) => plain::one_line(&external.about),
            Self::Blank => String::new(),
        }
    }
}

/// An issue being filed.
#[derive(Clone, Debug, PartialEq)]
pub struct CreateSheet {
    pub step: CreateStep,
    /// Where it is filed: none while no repository is known that could take
    /// it.
    pub target: Option<CreateTarget>,
    /// The templates of `target`, where they were read.
    templates: Option<IssueTemplates>,
    reading: Option<u64>,
    pub cursor: usize,
    pub field: CreateField,
    pub title: String,
    pub body: String,
    pub labels: Vec<String>,
    pub assignees: Vec<String>,
    /// What the template began the form with, by which what was typed is
    /// known.
    begun: (String, String),
    /// The Session it may be linked to, which lives on the Server it is
    /// filed through.
    active: Option<ActiveSession>,
    pub link: bool,
    /// The labels its repository has, where they were read to show those
    /// chosen in their own colours, and the ask reading them.
    known_labels: Vec<IssueLabel>,
    reading_labels: Option<u64>,
    /// The labels or assignees being chosen, over the form.
    pub picking: Option<ChoicesSheet>,
    pub(super) filing: Option<u64>,
    pub failure: Option<String>,
    discarding: bool,
}

impl CreateSheet {
    /// The label `name` as its repository has it, its colour among it where
    /// that is known.
    pub fn label(&self, name: &str) -> IssueLabel {
        self.known_labels
            .iter()
            .find(|label| label.name == name)
            .cloned()
            .unwrap_or_else(|| IssueLabel {
                name: name.to_owned(),
                color: None,
                description: None,
            })
    }

    /// Takes `labels` as some its repository has, beside those already known:
    /// a search reads only the ones it matches.
    pub(super) fn know_labels(&mut self, labels: &[IssueLabel]) {
        self.known_labels
            .retain(|known| !labels.iter().any(|label| label.name == known.name));
        self.known_labels.extend_from_slice(labels);
    }

    /// Whether `id` read those labels, which it no longer does.
    pub(super) fn read_labels_with(&mut self, id: u64) -> bool {
        self.reading_labels
            .take_if(|reading| *reading == id)
            .is_some()
    }

    /// Whether letting go of what was typed was asked for once, and is asked
    /// again.
    pub const fn is_discarding(&self) -> bool {
        self.discarding
    }

    pub const fn is_filing(&self) -> bool {
        self.filing.is_some()
    }

    /// Whether the templates are being read.
    pub const fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// The Session the issue may be linked to as it is filed: one on another
    /// Server cannot be.
    pub fn linkable(&self) -> Option<&ActiveSession> {
        let target = self.target.as_ref()?;
        self.active
            .as_ref()
            .filter(|active| active.session.origin == target.origin)
    }

    fn is_typed(&self) -> bool {
        self.step == CreateStep::Form && (self.title != self.begun.0 || self.body != self.begun.1)
    }

    pub(super) fn text_field(&self) -> Option<(TextField, &str)> {
        if self.filing.is_some() || self.step != CreateStep::Form || !sheets::takes_text(self.field)
        {
            return None;
        }
        Some(match self.field {
            CreateField::Body => (TextField::CreateBody, &self.body),
            _ => (TextField::CreateTitle, &self.title),
        })
    }

    pub(super) fn set_text(&mut self, text: String) {
        match self.field {
            CreateField::Title => self.title = text,
            CreateField::Body => self.body = text,
            CreateField::Labels | CreateField::Assignees | CreateField::Link => return,
        }
        if std::mem::take(&mut self.discarding) {
            self.failure = None;
        }
    }

    pub(super) fn move_by(&mut self, by: isize, rows: usize) {
        if self.step == CreateStep::Template {
            self.cursor = self
                .cursor
                .saturating_add_signed(by)
                .min(rows.saturating_sub(1));
        }
    }
}

impl IssuesBrowser {
    /// Every repository an issue may be filed in from here, this machine's
    /// first and each once on each Server.
    pub fn create_targets(&self) -> Vec<CreateTarget> {
        let mut targets: Vec<CreateTarget> = Vec::new();
        for (origin, server) in &self.servers {
            for entry in server.scopes.iter().flat_map(|scopes| &scopes.scopes) {
                let scope = canonical_scope(&entry.scope);
                let listed = targets.iter().any(|target| {
                    target.origin == *origin && canonical_scope(&target.scope) == scope
                });
                if listed || !entry.writable {
                    continue;
                }
                targets.push(CreateTarget {
                    origin: origin.clone(),
                    scope: entry.scope.clone(),
                    workspace: server
                        .workspace(&entry.workspace_id)
                        .map_or_else(String::new, |workspace| workspace_name(&workspace.path)),
                    enabled: entry.issues_enabled != Some(false),
                });
            }
        }
        targets
    }

    /// Begins filing an issue: in the repository of the issue selected, or
    /// the first that takes any; `active` being the top-level Session open
    /// behind the browser.
    pub fn open_create(&mut self, active: Option<ActiveSession>) {
        self.opening = None;
        self.notice = None;
        self.set_aside_writing();
        if self.open_given_back(|sheet| matches!(sheet, IssuesSheet::Create(_))) {
            return;
        }
        self.sheet = Some(IssuesSheet::Create(Box::new(CreateSheet {
            step: CreateStep::Template,
            target: None,
            templates: None,
            reading: None,
            cursor: 0,
            field: CreateField::Title,
            title: String::new(),
            body: String::new(),
            labels: Vec::new(),
            assignees: Vec::new(),
            begun: (String::new(), String::new()),
            link: active.is_some(),
            active,
            known_labels: Vec::new(),
            reading_labels: None,
            picking: None,
            filing: None,
            failure: None,
            discarding: false,
        })));
        self.settle_create_targets();
    }

    /// Stands an issue being filed in a repository, once any is known.
    pub(super) fn settle_create_targets(&mut self) {
        if !matches!(&self.sheet, Some(IssuesSheet::Create(sheet)) if sheet.target.is_none()) {
            return;
        }
        let selected = self
            .selected()
            .map(|at| (at.origin, canonical_scope(&at.issue.scope_ref())));
        let targets = self.create_targets();
        let target = targets
            .iter()
            .find(|target| {
                target.enabled
                    && selected.as_ref().is_some_and(|(origin, scope)| {
                        target.origin == *origin && canonical_scope(&target.scope) == *scope
                    })
            })
            .or_else(|| targets.iter().find(|target| target.enabled))
            .or(targets.first())
            .cloned();
        if let Some(target) = target {
            self.stand_create_in(target);
        }
    }

    /// Reads the labels the repository filed in has, where the form holds any
    /// whose colour is not known: for a Client that shows them in it.
    pub fn read_draft_labels(&mut self) {
        let Some(IssuesSheet::Create(sheet)) = &self.sheet else {
            return;
        };
        let known = sheet.reading_labels.is_some()
            || sheet
                .labels
                .iter()
                .all(|name| sheet.known_labels.iter().any(|label| label.name == *name));
        let Some(target) = sheet.target.clone().filter(|_| !known) else {
            return;
        };
        let id = self.ask(
            &target.origin,
            Pending::Candidates,
            IssuesRequest::Candidates(IssueCandidatesRequest {
                scope: target.scope,
                query: None,
            }),
        );
        if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet {
            sheet.reading_labels = Some(id);
        }
    }

    /// Has the issue being filed stand in `target`, as choosing it from the
    /// repositories offered does, at the first step alone.
    pub fn choose_create_target(&mut self, target: &CreateTarget) {
        let stands = matches!(
            &self.sheet,
            Some(IssuesSheet::Create(sheet))
                if sheet.step == CreateStep::Template && sheet.target.as_ref() != Some(target)
        );
        if stands && self.create_targets().contains(target) {
            self.stand_create_in(target.clone());
        }
    }

    /// Moves focus to `field` of the form, where the form has it.
    pub fn focus_create_field(&mut self, field: CreateField) {
        if self.create_fields().contains(&field)
            && let Some(IssuesSheet::Create(sheet)) = &mut self.sheet
        {
            sheet.field = field;
        }
    }

    fn stand_create_in(&mut self, target: CreateTarget) {
        let id = target.enabled.then(|| {
            self.ask(
                &target.origin,
                Pending::Templates(target.clone()),
                IssuesRequest::Templates(IssueTemplatesRequest {
                    scope: target.scope.clone(),
                }),
            )
        });
        if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet {
            sheet.target = Some(target);
            sheet.templates = None;
            sheet.known_labels.clear();
            sheet.reading_labels = None;
            sheet.reading = id;
            sheet.cursor = 0;
            sheet.failure = None;
        }
    }

    pub(super) fn take_templates(
        &mut self,
        id: u64,
        target: &CreateTarget,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let now = self.now();
        let Some(IssuesSheet::Create(sheet)) = &mut self.sheet else {
            return;
        };
        if sheet.reading != Some(id) {
            return;
        }
        sheet.reading = None;
        match answered!(result, Templates) {
            Ok(templates) => {
                if let Some(target) = &mut sheet.target {
                    target.enabled = templates.issues_enabled;
                }
                sheet.templates = Some(templates);
            }
            Err(failure) => {
                let guidance =
                    failure.guidance(&target.origin, Some(&target.scope.host), now, false);
                sheet.failure = Some(format!("Couldn't read its templates: {}", guidance.message));
            }
        }
    }

    /// What an issue may be filed from in the repository chosen: its
    /// templates, the places it sends people instead, and nothing at all
    /// where it allows that — as it does where its templates could not be
    /// read.
    pub fn template_rows(&self) -> Vec<TemplateRow> {
        let Some(IssuesSheet::Create(sheet)) = &self.sheet else {
            return Vec::new();
        };
        if sheet.reading.is_some() || !sheet.target.as_ref().is_some_and(|target| target.enabled) {
            return Vec::new();
        }
        let Some(templates) = &sheet.templates else {
            return vec![TemplateRow::Blank];
        };
        let external = templates
            .external_templates
            .iter()
            .filter(|external| plain::web_url(&external.url).is_some());
        let mut rows = templates
            .templates
            .iter()
            .cloned()
            .map(TemplateRow::Template)
            .chain(external.cloned().map(TemplateRow::External))
            .collect::<Vec<_>>();
        if templates.blank_issues_enabled || templates.templates.is_empty() {
            rows.push(TemplateRow::Blank);
        }
        rows
    }

    /// The fields of the form, in order: the link only where it may be made.
    pub fn create_fields(&self) -> Vec<CreateField> {
        let Some(IssuesSheet::Create(sheet)) = &self.sheet else {
            return Vec::new();
        };
        let mut fields = vec![
            CreateField::Title,
            CreateField::Body,
            CreateField::Labels,
            CreateField::Assignees,
        ];
        if sheet.linkable().is_some() {
            fields.push(CreateField::Link);
        }
        fields
    }

    /// The first step turns to the next repository, and the second to the
    /// next field.
    pub(super) fn next_create_field(&mut self, forward: bool) {
        let Some(IssuesSheet::Create(sheet)) = &self.sheet else {
            return;
        };
        let turned = |at: usize, of: usize| {
            if forward {
                (at + 1) % of
            } else {
                (at + of - 1) % of
            }
        };
        match sheet.step {
            CreateStep::Template => {
                let targets = self.create_targets();
                if targets.is_empty() {
                    return;
                }
                let at = targets
                    .iter()
                    .position(|target| {
                        sheet.target.as_ref().is_some_and(|stood| {
                            stood.origin == target.origin && stood.scope == target.scope
                        })
                    })
                    .unwrap_or(0);
                self.stand_create_in(targets[turned(at, targets.len())].clone());
            }
            CreateStep::Form => {
                let fields = self.create_fields();
                let at = fields
                    .iter()
                    .position(|field| *field == sheet.field)
                    .unwrap_or(0);
                let next = fields[turned(at, fields.len())];
                if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet {
                    sheet.field = next;
                }
            }
        }
    }

    /// Moves on from the template focused, or opens the form's labels or
    /// assignees.
    pub(super) fn activate_create(&mut self) -> IssuesOutcome {
        let row = self.template_rows();
        let Some(IssuesSheet::Create(sheet)) = &mut self.sheet else {
            return IssuesOutcome::Nothing;
        };
        if sheet.step == CreateStep::Form {
            match sheet.field {
                CreateField::Title => sheet.field = CreateField::Body,
                CreateField::Labels => self.open_draft_choices(PickerKind::Labels),
                CreateField::Assignees => self.open_draft_choices(PickerKind::Assignees),
                CreateField::Link => self.toggle_create_link(),
                CreateField::Body => {}
            }
            return IssuesOutcome::Nothing;
        }
        if sheet.target.as_ref().is_some_and(|target| !target.enabled) {
            sheet.failure =
                Some("This fork doesn't take issues — choose another repository".into());
            return IssuesOutcome::Nothing;
        }
        let Some(row) = row.get(sheet.cursor.min(row.len().saturating_sub(1))) else {
            return IssuesOutcome::Nothing;
        };
        let (title, body, labels, assignees) = match row {
            TemplateRow::External(external) => {
                return plain::web_url(&external.url).map_or(IssuesOutcome::Nothing, |url| {
                    IssuesOutcome::OpenLink(url.to_owned())
                });
            }
            TemplateRow::Template(template) => (
                // One ending "Bug: " is there to be typed after.
                plain::drawn(&template.title).trim_start().to_owned(),
                plain::prose(&template.body),
                template.labels.clone(),
                template.assignees.clone(),
            ),
            TemplateRow::Blank => Default::default(),
        };
        sheet.begun = (title.clone(), body.clone());
        sheet.title = title;
        sheet.body = body;
        sheet.labels = labels;
        sheet.assignees = assignees;
        sheet.step = CreateStep::Form;
        sheet.field = CreateField::Title;
        sheet.failure = None;
        IssuesOutcome::Nothing
    }

    pub(super) fn toggle_create_link(&mut self) {
        if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet
            && sheet.step == CreateStep::Form
            && sheet.field == CreateField::Link
        {
            sheet.link = !sheet.link;
        }
    }

    /// Files the issue as its form says.
    pub(super) fn file_issue(&mut self) {
        let Some(IssuesSheet::Create(sheet)) = &mut self.sheet else {
            return;
        };
        let Some(target) = sheet
            .target
            .clone()
            .filter(|_| sheet.filing.is_none() && sheet.step == CreateStep::Form)
        else {
            return;
        };
        let title = plain::one_line(&sheet.title);
        if title.is_empty() {
            sheet.field = CreateField::Title;
            sheet.failure = Some("An issue needs a title".to_owned());
            return;
        }
        sheet.failure = None;
        sheet.discarding = false;
        let request = CreateIssueRequest {
            scope: target.scope.clone(),
            title,
            body: sheet.body.clone(),
            labels: sheet.labels.clone(),
            assignees: sheet.assignees.clone(),
            session_id: sheet
                .linkable()
                .filter(|_| sheet.link)
                .map(|active| active.session.session_id),
            relationships: None,
        };
        let id = self.ask(
            &target.origin.clone(),
            Pending::Create(target),
            IssuesRequest::Create(Box::new(request)),
        );
        if let Some(IssuesSheet::Create(sheet)) = &mut self.sheet {
            sheet.filing = Some(id);
        }
    }

    pub(super) fn take_created(
        &mut self,
        id: u64,
        target: &CreateTarget,
        result: Result<IssuesResponse, IssueFailure>,
    ) {
        let awaited = self.sheet.as_ref().is_some_and(|sheet| sheet.awaits(id));
        match answered!(result, Detail) {
            Ok(detail) => {
                self.sent.remove(&id);
                let at = IssueAt::new(target.origin.clone(), &detail.summary.issue);
                self.take_changed(&at, *detail, true);
                self.list_filed(&at);
                let key = self
                    .summary_of(&at)
                    .map_or_else(String::new, |summary| summary.display_key.clone());
                // A sheet closed while it was filed leaves the reader where
                // they went.
                if awaited {
                    self.sheet = None;
                    self.selected = Some(at);
                    self.set_focus(IssuesFocus::Reader);
                }
                self.say(format!("Filed {key}"), StatusRole::Success);
            }
            Err(failure) => {
                let guidance =
                    failure.guidance(&target.origin, Some(&target.scope.host), self.now(), false);
                let why = format!("Couldn't file the issue: {}", guidance.message);
                match &mut self.sheet {
                    Some(sheet) if awaited => sheet.fail(why),
                    _ => self.give_back(id, why, guidance.role),
                }
            }
        }
    }

    /// Steps back from the form to the templates, or out of the sheet, what
    /// was typed let go of only once asked twice.
    pub(super) fn leave_create(&mut self) {
        let Some(IssuesSheet::Create(sheet)) = &mut self.sheet else {
            return;
        };
        if sheet.picking.take().is_some() {
            return;
        }
        if sheet.step == CreateStep::Template {
            self.sheet = None;
            return;
        }
        if sheet.is_typed() && !sheet.discarding {
            sheet.discarding = true;
            sheet.failure = Some(sheets::discard_words().to_owned());
            return;
        }
        sheet.discarding = false;
        sheet.failure = None;
        sheet.step = CreateStep::Template;
    }
}
