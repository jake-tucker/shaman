//! The stacked git actions, a dialog over the window: what one is to do, and one as it runs and as it ended.
//!
//! Its foot never scrolls. It says what the action would do, whole: how many files, onto which branch, to which remote,
//! the message's first line and the pull request's title, its base and whether it is a draft; and beneath that what
//! carries it out. The model begins no action its reader was not shown, so the part of the foot that says it reports as
//! Rune draws all of it ([`Window::plan_seen`]), under a key of its own for each plan. A window too small to show it
//! all says so in its place, and offers nothing to press. What an act came to is said in room the foot always keeps,
//! so saying it never pushes the plan out of sight.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{El, IntersectionSpec, ScrollSpec, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit, Spinner, TextArea, TextInput};
use shaman_client_model::pull_request_work::{
    ACTIONS, ActionPlan, ActionRun, ActionsReading, CopyStanding, FilesReading, GIT_ACTIONS,
    NextTry, OutputKind, PhaseStanding, RunStanding, WRITING, WRITTEN_AS_IT_RUNS, WorkField,
    WorkSheet, WorktreeAt, action_label, phase_label,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{GitActionErrorKind, GitActionPhase, GitStackedAction, WorkingTreeChange};

use super::parts::{self, BRANCH_ICON, MARGIN, Sheet, act, choice, heading};
use super::{WorkAct, does};
use crate::issues::parts as said;
use crate::theme;
use crate::window::Window;

#[cfg(test)]
pub(crate) const DIALOG_KEY: &str = "git-actions-dialog";
pub(crate) const FOOT_KEY: &str = "git-foot";
pub(crate) const PLAN_KEY: &str = "git-plan";
pub(crate) const NOTICE_KEY: &str = "git-notice";
pub(crate) const REFUSAL_KEY: &str = "git-refusal";
pub(crate) const TOO_SMALL_KEY: &str = "git-too-small";
pub(crate) const SUBMIT_KEY: &str = "git-submit";
pub(crate) const RETRY_KEY: &str = "git-retry";
pub(crate) const STOP_KEY: &str = "git-stop";
pub(crate) const AGAIN_KEY: &str = "git-set-out-again";
pub(crate) const OPEN_KEY: &str = "git-open-created";
pub(crate) const DONE_KEY: &str = "git-done";
pub(crate) const BRANCH_KEY: &str = "git-feature-branch";
pub(crate) const DRAFT_KEY: &str = "git-draft";
pub(crate) const BASE_KEY: &str = "git-base";
pub(crate) const ALL_FILES_KEY: &str = "git-files-all";
pub(crate) const CHOSEN_FILES_KEY: &str = "git-files-chosen";
pub(crate) const MESSAGE_KEY: &str = "git-message";
pub(crate) const TITLE_KEY: &str = "git-title";
pub(crate) const BODY_KEY: &str = "git-description";
pub(crate) const TEMPLATE_KEY: &str = "git-template";
pub(crate) const PHASES_KEY: &str = "git-phases";
pub(crate) const OUTPUT_KEY: &str = "git-output";
pub(crate) const OUTCOME_KEY: &str = "git-outcome";
pub(crate) const ERROR_KEY: &str = "git-error";

/// What a window too small to show what an action does says in its place.
pub(crate) const TOO_SMALL: &str =
    "This window is too small to show all of what this does. Make it larger to go on.";

const WIDTH: f32 = 680.0;
/// How tall the dialog's title line stands, with the least of what it scrolls that may stand under it.
const HEAD: f32 = 46.0;
const LEAST_BODY: f32 = 56.0;
/// The room the foot keeps for what an act came to: two lines of it.
const NOTICE_ROOM: f32 = 36.0;
/// How tall the files, and what the hooks write, grow before they scroll.
const FILES_HEIGHT: f32 = 150.0;
const OUTPUT_HEIGHT: f32 = 260.0;
/// How many files are listed: past that only their number is.
const FILES_LISTED: usize = 400;

pub(crate) fn action_key(action: GitStackedAction) -> String {
    format!("git-action-{action:?}")
}

pub(crate) fn file_key(path: &str) -> String {
    format!("git-file-{path}")
}

/// The key of what words are written again by: the message's, or the pull request's.
pub(crate) const fn again_key(pull_request: bool) -> &'static str {
    if pull_request {
        "git-title-again"
    } else {
        "git-message-again"
    }
}

/// What tells one plan from another, for what is drawn of it.
pub(crate) fn identity(plan: &ActionPlan) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    format!("{plan:?}").hash(&mut hasher);
    hasher.finish()
}

pub(crate) fn view(window: &Window, kit: &Kit, layer: &mut Vec<El>) {
    let work = window.model.work();
    let Some(WorkSheet::Actions(sheet)) = work.sheet() else {
        return;
    };
    let Some(reading) = work.actions_reading() else {
        return;
    };
    let at = &sheet.place.at;
    let (body, foot) = match work.run(at) {
        Some(run) => (
            ran(window, run, &reading, kit),
            run_foot(window, run, &reading, at, kit),
        ),
        None => (
            set_out(window, &reading, kit),
            begin_foot(window, &reading, at, kit),
        ),
    };
    Sheet {
        prefix: "git-actions",
        title: GIT_ACTIONS,
        mark: &BRANCH_ICON,
        about: reading.branch.as_ref().map(|branch| format!("on {branch}")),
        width: WIDTH,
        window: window.viewport[1],
        body,
        foot,
        on_key: |window, ev, tx| super::sheet_key(window, ev, tx, WorkAct::Close),
    }
    .draw(kit, layer);
}

// ---- What one is to do ----

fn set_out(window: &Window, reading: &ActionsReading<'_>, kit: &Kit) -> El {
    let mut actions = row()
        .role("radiogroup")
        .label("What to do")
        .w_full()
        .gap(4.0)
        .flex_wrap();
    for action in ACTIONS {
        actions = actions.child(choice(
            action_label(action),
            "radio",
            action == reading.action,
            action_key(action),
            WorkAct::Action(action),
            kit,
        ));
    }
    let mut body = col()
        .w_full()
        .min_w(0.0)
        .padding(16.0)
        .gap(12.0)
        .child(actions);
    if let Some((words, role)) = &reading.standing {
        body = body.child(said::said(*role, words, kit).key("git-standing"));
    }
    if let Some(refusal) = &reading.refusal {
        let tone = theme::role_tone(kit, StatusRole::Warning);
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(tone.bg)
                .border(1.0, tone.border)
                .child(said::said(StatusRole::Warning, refusal, kit).key(REFUSAL_KEY)),
        );
    }
    let commits = reading.action.commits();
    let opens = reading.action.creates_pull_request();
    if commits || opens {
        let mut options = row().w_full().min_w(0.0).gap(18.0).flex_wrap().center_y();
        if commits {
            options = options.child(
                Checkbox::new(reading.makes_branch)
                    .label("Create feature branch")
                    .on_toggle_tx(does(WorkAct::FeatureBranch))
                    .build(kit)
                    .key(BRANCH_KEY),
            );
        }
        if opens {
            options = options
                .child(
                    Checkbox::new(reading.draft)
                        .label("Draft pull request")
                        .on_toggle_tx(does(WorkAct::Draft))
                        .build(kit)
                        .key(DRAFT_KEY),
                )
                .child(
                    row()
                        .gap(8.0)
                        .center_y()
                        .child(text("Base").font(kit.ty.small).color(kit.c.text_muted))
                        .child(
                            TextInput::new(&window.pr.fields.base)
                                .label("Base branch")
                                .placeholder(reading.base.clone())
                                .width(Some(170.0))
                                .on_edit(|window: &mut Window| &mut window.pr.fields.base)
                                .on_change(|window: &mut Window, _| {
                                    window.work_field_edited(WorkField::BaseBranch);
                                })
                                .build(kit)
                                .key(BASE_KEY),
                        ),
                );
        }
        body = body.child(options);
    }
    if let Some(files) = &reading.files {
        body = body.child(files_to_commit(files, kit));
    }
    if let Some((_, standing)) = &reading.message {
        body = body.child(message(window, standing, true, kit));
    }
    if let Some((_, _, standing)) = &reading.pull_request {
        body = body.child(pull_request(
            window,
            standing,
            reading.template.as_deref(),
            true,
            kit,
        ));
    }
    body
}

const fn change_word(change: WorkingTreeChange) -> (&'static str, &'static str) {
    match change {
        WorkingTreeChange::Added => ("A", "added"),
        WorkingTreeChange::Modified => ("M", "modified"),
        WorkingTreeChange::Deleted => ("D", "deleted"),
        WorkingTreeChange::Renamed => ("R", "renamed"),
        WorkingTreeChange::Copied => ("C", "copied"),
        WorkingTreeChange::TypeChanged => ("T", "its type changed"),
        WorkingTreeChange::Unmerged => ("U", "unmerged"),
        WorkingTreeChange::Unknown => ("?", "changed"),
    }
}

/// What is to be committed: everything changed, or only the files chosen, each listed either way.
fn files_to_commit(files: &FilesReading, kit: &Kit) -> El {
    let c = &kit.c;
    let chosen = files.chosen.as_ref();
    let turn = |words: String, on: bool, key: &'static str| {
        let chip = choice(words, "radio", on, key, WorkAct::Files, kit);
        // Pressing the one that stands turns to nothing else.
        if on {
            chip.on_press(|_: &mut Window| {})
        } else {
            chip
        }
    };
    let head = row()
        .w_full()
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .child(heading("Files to commit", kit).grow(1.0))
        .child(turn(
            format!("All changes ({})", files.total),
            chosen.is_none(),
            ALL_FILES_KEY,
        ))
        .child(turn(
            match chosen {
                Some((count, _)) => format!("Selected ({count}/{})", files.total),
                None => "Selected…".to_owned(),
            },
            chosen.is_some(),
            CHOSEN_FILES_KEY,
        ));
    let line = |change: WorkingTreeChange, path: &str| {
        let (letter, word) = change_word(change);
        [
            text(letter)
                .font(kit.ty.mono)
                .color(c.text_muted)
                .role("img")
                .label(word)
                .help(word),
            text(path.to_owned())
                .font(kit.ty.small)
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        ]
    };
    let mut list = col()
        .key("git-files")
        .role("group")
        .label("Files to commit")
        .w_full()
        .min_w(0.0)
        .max_h(FILES_HEIGHT)
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .scroll(ScrollSpec::default());
    match chosen {
        Some((_, rows)) => {
            for file in rows.iter().take(FILES_LISTED) {
                list = list.child(
                    row()
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .center_y()
                        .child(
                            Checkbox::new(file.selected)
                                .label(file.shown.clone())
                                .hide_label()
                                .on_toggle_tx(does(WorkAct::File(file.path.clone())))
                                .build(kit)
                                .key(file_key(&file.path)),
                        )
                        .children(line(file.change, &file.shown)),
                );
            }
        }
        None => {
            for (change, path) in files.changed.iter().take(FILES_LISTED) {
                list = list.child(
                    row()
                        .key(file_key(path))
                        .w_full()
                        .min_w(0.0)
                        .gap(8.0)
                        .py(1.0)
                        .center_y()
                        .children(line(*change, path)),
                );
            }
        }
    }
    if files.total > FILES_LISTED {
        list = list.child(said::quiet(
            format!("and {} more", files.total - FILES_LISTED),
            kit,
        ));
    }
    let mut built = col().w_full().min_w(0.0).gap(6.0).child(head);
    if files.total > 0 {
        built = built.child(list);
    }
    if chosen.is_some() {
        built = built.child(said::quiet(
            "Only these are committed. What you staged yourself stays as it is.",
            kit,
        ));
    }
    built
}

/// What heads words written for an action: what they are of, what they follow, and what has them written again.
fn words_head(
    words: &'static str,
    standing: &CopyStanding,
    beside: Option<El>,
    again: Option<bool>,
    kit: &Kit,
) -> El {
    let mut head = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .center_y()
        .child(heading(words, kit))
        .children(
            standing
                .follows
                .map(|follows| said::quiet(format!("({follows})"), kit)),
        )
        .children(beside)
        .child(el().grow(1.0));
    if standing.writing {
        head = head.child(
            row()
                .role("status")
                .gap(6.0)
                .center_y()
                .child(Spinner::new().size(11.0).color(kit.c.icon_muted).build(kit))
                .child(said::quiet(WRITING, kit)),
        );
    } else if let Some(pull_request) = again {
        head = head.child(act(
            "Regenerate",
            ButtonVariant::Ghost,
            again_key(pull_request),
            WorkAct::WriteAgain,
            kit,
        ));
    }
    head
}

fn note(standing: &CopyStanding, key: &'static str, kit: &Kit) -> Option<El> {
    standing
        .note
        .as_ref()
        .map(|note| said::said(StatusRole::Info, note, kit).key(key))
}

/// The commit's message.
fn message(window: &Window, standing: &CopyStanding, again: bool, kit: &Kit) -> El {
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(words_head(
            "Commit message",
            standing,
            None,
            again.then_some(false),
            kit,
        ))
        .child(
            TextArea::new(&window.pr.fields.message)
                .label("Commit message")
                .placeholder(WRITTEN_AS_IT_RUNS)
                .width(None)
                .auto_grow(2, 8)
                .return_inserts_newline(true)
                .on_edit(|window: &mut Window| &mut window.pr.fields.message)
                .on_change(|window: &mut Window, _| {
                    window.work_field_edited(WorkField::CommitMessage);
                })
                .build(kit)
                .key(MESSAGE_KEY),
        )
        .children(note(standing, "git-message-note", kit))
}

/// A pull request's title and description.
fn pull_request(
    window: &Window,
    standing: &CopyStanding,
    template: Option<&str>,
    again: bool,
    kit: &Kit,
) -> El {
    let template = template.map(|template| {
        said::pill(None, template.to_owned(), kit)
            .key(TEMPLATE_KEY)
            .label(format!("The description follows {template}"))
            .help("The description follows this template")
            .max_w(280.0)
    });
    col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(words_head(
            "Pull request",
            standing,
            template,
            again.then_some(true),
            kit,
        ))
        .child(
            TextInput::new(&window.pr.fields.title)
                .label("Pull request title")
                .placeholder(format!("Title · {}", WRITTEN_AS_IT_RUNS.to_lowercase()))
                .width(None)
                .on_edit(|window: &mut Window| &mut window.pr.fields.title)
                .on_change(|window: &mut Window, _| {
                    window.work_field_edited(WorkField::PullRequestTitle);
                })
                .build(kit)
                .key(TITLE_KEY),
        )
        .child(
            TextArea::new(&window.pr.fields.body)
                .label("Pull request description")
                .placeholder("Description (Markdown)")
                .width(None)
                .auto_grow(3, 10)
                .return_inserts_newline(true)
                .on_edit(|window: &mut Window| &mut window.pr.fields.body)
                .on_change(|window: &mut Window, _| {
                    window.work_field_edited(WorkField::PullRequestBody);
                })
                .build(kit)
                .key(BODY_KEY),
        )
        .children(note(standing, "git-pull-request-note", kit))
}

// ---- The foot: what it does, and what carries it out ----

/// One fact of a plan.
fn fact(named: &'static str, words: String, kit: &Kit) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .gap(10.0)
        .child(
            text(named)
                .font(kit.ty.small)
                .color(kit.c.text_muted)
                .w(86.0),
        )
        .child(
            text(words)
                .font(kit.ty.small)
                .color(kit.c.text_base)
                .wrap_anywhere()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
}

/// What `plan` does, whole, telling the window as all of it stands on the screen.
fn planned(
    window: &Window,
    plan: &Rc<ActionPlan>,
    reading: &ActionsReading<'_>,
    at: &WorktreeAt,
    kit: &Kit,
) -> El {
    let action = plan.action();
    let tree = window.model.work().tree(at);
    let branch = reading
        .branch
        .clone()
        .unwrap_or_else(|| "no branch".to_owned());
    let mut facts = col()
        .w_full()
        .min_w(0.0)
        .gap(3.0)
        .child(
            text(plan.words())
                .key("git-plan-words")
                .font(kit.ty.small_medium)
                .color(kit.c.text_base)
                .wrap_anywhere()
                .min_w(0.0),
        )
        .child(fact(
            "Branch",
            if action.commits() && reading.makes_branch {
                format!("a new branch from {branch}")
            } else {
                branch
            },
            kit,
        ));
    if action.pushes() || action.creates_pull_request() {
        let upstream = tree.and_then(|tree| tree.upstream_ref.as_deref());
        let remote = upstream
            .or_else(|| tree.and_then(|tree| tree.default_base_branch.as_deref()))
            .and_then(|named| named.split_once('/'))
            .map(|(remote, _)| shaman_client_model::issues::plain::one_line(remote));
        let to = match (upstream, remote) {
            (Some(upstream), _) if !reading.makes_branch => {
                shaman_client_model::issues::plain::one_line(upstream)
            }
            (_, Some(remote)) => format!("{remote}, as a branch of its own name"),
            _ => "the repository's remote".to_owned(),
        };
        facts = facts.child(fact("Pushes to", to, kit));
    }
    if action.commits() {
        facts = facts.child(fact(
            "Message",
            plan.message()
                .unwrap_or_else(|| "Written as it runs".to_owned()),
            kit,
        ));
    }
    if let Some((title, _, _)) = reading
        .pull_request
        .as_ref()
        .filter(|_| action.creates_pull_request())
    {
        let title = shaman_client_model::issues::plain::one_line(title.text);
        let title = if title.is_empty() {
            "Titled as it runs".to_owned()
        } else {
            title
        };
        facts = facts.child(fact(
            "Pull request",
            format!(
                "{title} · into {}{}",
                reading.base,
                if reading.draft { " · draft" } else { "" }
            ),
            kit,
        ));
    }
    let seen = Rc::clone(plan);
    // Keyed by the plan, so each is reported as it comes to stand there whole.
    el().key(PLAN_KEY).w_full().min_w(0.0).child(
        facts
            .key(format!("git-plan-{:x}", identity(plan)))
            .on_intersection(
                IntersectionSpec::new().thresholds(&[0.0, 0.999]),
                move |window: &mut Window, seeing, _| {
                    window.plan_seen(&seen, seeing.intersection_ratio >= 0.999);
                },
            ),
    )
}

/// Whether the window has room for a foot saying all of `plan`, by what one drawn of it was measured to need: none
/// where none has been drawn at this width yet, which has one drawn to be measured.
pub(crate) fn has_room(window: &Window, plan: &ActionPlan) -> Option<bool> {
    let [width, height] = window.viewport;
    let (of, at, needs) = window.pr.foot?;
    (of == identity(plan) && at == width)
        .then_some(needs + HEAD + LEAST_BODY + 2.0 * MARGIN <= height)
}

/// The foot: `plan` whole, the room kept for what an act came to, and `acts`; or, in a window with no room for the
/// plan, that.
fn foot(
    window: &Window,
    plan: Option<&Rc<ActionPlan>>,
    reading: &ActionsReading<'_>,
    at: &WorktreeAt,
    above: Vec<El>,
    acts: impl FnOnce(bool) -> El,
    kit: &Kit,
) -> El {
    let built = col()
        .key(FOOT_KEY)
        .w_full()
        .min_w(0.0)
        .px(16.0)
        .py(12.0)
        .gap(8.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], kit.c.border_base);
    let named = plan.map(|plan| identity(plan));
    if plan.is_some_and(|plan| has_room(window, plan) == Some(false)) {
        return built
            .key("git-foot-small")
            .child(said::said(StatusRole::Warning, TOO_SMALL, kit).key(TOO_SMALL_KEY));
    }
    let notice = window.model.work().notice();
    let mut built = built
        .children(above)
        .children(plan.map(|plan| planned(window, plan, reading, at, kit)))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .min_h(NOTICE_ROOM)
                .center_y()
                .children(notice.map(|notice| parts::notice(notice, NOTICE_KEY, kit))),
        )
        .child(acts(plan.is_some()));
    if let Some(named) = named {
        built = built.on_layout(move |window: &mut Window, rect| {
            let measured = Some((named, window.viewport[0], rect[3]));
            if window.pr.foot != measured {
                window.pr.foot = measured;
            }
        });
    }
    built
}

fn begin_foot(window: &Window, reading: &ActionsReading<'_>, at: &WorktreeAt, kit: &Kit) -> El {
    let plan = window.model.work().action_plan().map(Rc::new);
    let phases = steps(
        reading
            .phases
            .iter()
            .map(|phase| (*phase, PhaseStanding::Waiting)),
        kit,
    );
    foot(
        window,
        plan.as_ref(),
        reading,
        at,
        Vec::new(),
        |may| {
            row()
                .w_full()
                .gap(8.0)
                .flex_wrap()
                .center_y()
                .child(row().grow(1.0).min_w(0.0).child(phases))
                .child(act(
                    "Cancel",
                    ButtonVariant::Ghost,
                    "git-cancel",
                    WorkAct::Close,
                    kit,
                ))
                .child(
                    Button::new(action_label(reading.action))
                        .variant(ButtonVariant::Contrast)
                        .control_size(ControlSize::Small)
                        .disabled(!may)
                        .on_press(does(WorkAct::Submit))
                        .build(kit)
                        .key(SUBMIT_KEY),
                )
        },
        kit,
    )
}

// ---- One as it runs, and as it ended ----

/// The phases of an action, each by how it stands.
fn steps(phases: impl Iterator<Item = (GitActionPhase, PhaseStanding)>, kit: &Kit) -> El {
    let c = &kit.c;
    let mut line = row()
        .key(PHASES_KEY)
        .role("list")
        .label("Phases")
        .gap(6.0)
        .flex_wrap()
        .center_y();
    for (place, (phase, standing)) in phases.enumerate() {
        let (mark, word) = match standing {
            PhaseStanding::Waiting => (
                el().size(7.0, 7.0).radius(4.0).border(1.0, c.icon_muted),
                "waiting",
            ),
            PhaseStanding::Running => (
                Spinner::new()
                    .size(11.0)
                    .color(theme::role(kit, StatusRole::Info))
                    .build(kit),
                "running",
            ),
            PhaseStanding::Done => (
                icon(kit.glyph.check_small, 13.0).color(theme::role(kit, StatusRole::Success)),
                "done",
            ),
            PhaseStanding::Failed => (
                icon(kit.glyph.circle_x, 13.0).color(theme::role(kit, StatusRole::Error)),
                "failed",
            ),
            PhaseStanding::Cancelled => (
                icon(kit.glyph.circle_x, 13.0).color(theme::role(kit, StatusRole::Warning)),
                "cancelled",
            ),
        };
        if place > 0 {
            line = line.child(
                text("→")
                    .font(kit.ty.small)
                    .color(c.text_faint)
                    .a11y_hidden(),
            );
        }
        let name = phase_label(phase);
        line = line.child(
            row()
                .key(format!("git-phase-{phase:?}"))
                .role("listitem")
                .label(format!("{name}, {word}"))
                .gap(5.0)
                .center_y()
                .child(row().w(13.0).center().child(mark).a11y_hidden())
                .child(text(name).font(kit.ty.small_medium).color(
                    if standing == PhaseStanding::Waiting {
                        c.text_muted
                    } else {
                        c.text_base
                    },
                )),
        );
    }
    line
}

fn ran(window: &Window, run: &ActionRun, reading: &ActionsReading<'_>, kit: &Kit) -> El {
    let c = &kit.c;
    let mut body = col().w_full().min_w(0.0).padding(16.0).gap(12.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .flex_wrap()
            .center_y()
            .child(
                text(action_label(run.action()))
                    .font(kit.ty.ui_medium)
                    .color(c.text_base),
            )
            .child(steps(
                run.phases().iter().map(|step| (step.phase, step.standing)),
                kit,
            )),
    );
    let output = run.output();
    if !output.is_empty() {
        let mut lines = col()
            .key(OUTPUT_KEY)
            .role("log")
            .label("What the action and its hooks say")
            .w_full()
            .min_w(0.0)
            .max_h(OUTPUT_HEIGHT)
            .padding(10.0)
            .gap(1.0)
            .radius(kit.radius.md)
            .fill(c.bg_base)
            .border(1.0, c.border_muted)
            .scroll(ScrollSpec::stick_bottom());
        for (place, line) in output.lines().enumerate() {
            let color = match line.kind {
                OutputKind::Failed => c.danger.fg,
                OutputKind::Said => c.text_muted,
                OutputKind::Stdout | OutputKind::Stderr => c.text_base,
            };
            lines = lines.child(
                text(if line.text.is_empty() {
                    " ".to_owned()
                } else {
                    line.text.clone()
                })
                // By its place among all ever written, so one let go of moves none of the rest.
                .key(format!("git-output-{}", output.let_go() + place))
                .font(kit.ty.mono)
                .color(color)
                .selectable(true)
                .wrap_anywhere()
                .min_w(0.0),
            );
        }
        body = body.child(lines);
    }
    let outcome = run.outcome_lines();
    if !outcome.is_empty() {
        let mut lines = col().key(OUTCOME_KEY).w_full().min_w(0.0).gap(4.0);
        for (words, role) in &outcome {
            lines = lines.child(
                row()
                    .w_full()
                    .min_w(0.0)
                    .child(said::said(*role, words, kit)),
            );
        }
        body = body.child(lines);
    }
    let why = match run.standing() {
        RunStanding::Failed(error) if error.kind == GitActionErrorKind::Cancelled => {
            Some(("Cancelled".to_owned(), StatusRole::Warning))
        }
        RunStanding::Failed(error) => Some((parts::sentence(&error.message), StatusRole::Error)),
        RunStanding::Lost(why) => Some((why.clone(), StatusRole::Warning)),
        _ => None,
    };
    if let Some((words, role)) = why {
        let tone = theme::role_tone(kit, role);
        body = body.child(
            row()
                .w_full()
                .min_w(0.0)
                .px(10.0)
                .py(8.0)
                .radius(kit.radius.md)
                .fill(tone.bg)
                .border(1.0, tone.border)
                .child(said::said(role, &words, kit).key(ERROR_KEY)),
        );
        // Its words may be put right before it is tried again, those of what it did already being spent.
        let left = |phase: GitActionPhase| {
            run.phases()
                .iter()
                .any(|step| step.phase == phase && step.standing != PhaseStanding::Done)
        };
        if let Some((_, standing)) = &reading.message
            && left(GitActionPhase::Commit)
        {
            body = body.child(message(window, standing, false, kit));
        }
        if let Some((_, _, standing)) = &reading.pull_request
            && left(GitActionPhase::Pr)
        {
            body = body.child(pull_request(window, standing, None, false, kit));
        }
    }
    body
}

fn run_foot(
    window: &Window,
    run: &ActionRun,
    reading: &ActionsReading<'_>,
    at: &WorktreeAt,
    kit: &Kit,
) -> El {
    let work = window.model.work();
    let line = || row().w_full().gap(8.0).flex_wrap().center_y();
    let quiet = |words: &'static str| {
        said::quiet(words, kit)
            .wrap_anywhere()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
    };
    match run.standing() {
        RunStanding::Starting | RunStanding::Running { .. } => {
            let stopping = *run.standing() == (RunStanding::Running { stopping: true });
            foot(
                window,
                None,
                reading,
                at,
                Vec::new(),
                |_| {
                    line()
                        .child(quiet(
                            "Closing this leaves it running. What it did stays done if you stop it.",
                        ))
                        .child(act("Hide", ButtonVariant::Ghost, "git-hide", WorkAct::Close, kit))
                        .child(
                            Button::new(if stopping { "Stopping…" } else { "Cancel action" })
                                .variant(ButtonVariant::Danger)
                                .control_size(ControlSize::Small)
                                .disabled(stopping)
                                .on_press(does(WorkAct::Stop))
                                .build(kit)
                                .key(STOP_KEY),
                        )
                },
                kit,
            )
        }
        RunStanding::Finished => foot(
            window,
            None,
            reading,
            at,
            Vec::new(),
            |_| {
                let mut line = line().child(el().grow(1.0));
                if run.opened().is_some() {
                    line = line.child(act(
                        "Open on GitHub",
                        ButtonVariant::Outline,
                        OPEN_KEY,
                        WorkAct::OpenCreated,
                        kit,
                    ));
                }
                line.child(act(
                    "Done",
                    ButtonVariant::Contrast,
                    DONE_KEY,
                    WorkAct::Close,
                    kit,
                ))
            },
            kit,
        ),
        RunStanding::Failed(_) | RunStanding::Lost(_) => {
            let plan = work.action_plan().map(Rc::new);
            let next = work.next_try(at);
            let refusal = work.retry_refusal(at).filter(|_| plan.is_none());
            foot(
                window,
                plan.as_ref(),
                reading,
                at,
                refusal
                    .map(|refusal| said::said(StatusRole::Warning, &refusal, kit).key(REFUSAL_KEY))
                    .into_iter()
                    .collect(),
                |may| {
                    let mut line = line()
                        .child(quiet("What's done already stays done."))
                        .child(act(
                            "Set out another",
                            ButtonVariant::Ghost,
                            AGAIN_KEY,
                            WorkAct::SetOutAgain,
                            kit,
                        ));
                    if let Some(next) = next {
                        let (words, may) = match next {
                            NextTry::From(phase) => {
                                (format!("Retry from {}", phase_label(phase)), may)
                            }
                            // It changes nothing, so it waits on nothing being shown.
                            NextTry::AskAgain => ("Ask again what became of it".to_owned(), true),
                        };
                        line = line.child(
                            Button::new(words)
                                .variant(ButtonVariant::Contrast)
                                .control_size(ControlSize::Small)
                                .disabled(!may)
                                .on_press(does(WorkAct::Retry))
                                .build(kit)
                                .key(RETRY_KEY),
                        );
                    }
                    line
                },
                kit,
            )
        }
    }
}
