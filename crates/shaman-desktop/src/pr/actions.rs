//! The stacked git actions, a dialog over the window: what one is to do, and one as it runs and as it ended.
//!
//! Its foot never scrolls. It says every step of what the action would do ([`ActionPlan::steps`]), the files listed above
//! it, and beneath that what carries it out. The model begins no action its reader was not shown, so the part of the foot that says it reports as
//! Rune draws all of it ([`Window::plan_seen`]), under a key of its own for each plan. A window too small to show it
//! all says so in its place, and offers nothing to press. What an act came to is said in room the foot always keeps,
//! so saying it never pushes the plan out of sight.

use std::borrow::Cow;
use std::sync::Arc;

use rune::{El, GrowthSpec, IntersectionSpec, ScrollSpec, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit, Spinner, TextArea, TextInput};
use shaman_client_model::pull_request_work::{
    ACTIONS, ActionRun, ActionsReading, ChangedFile, ChosenFiles, CopyStanding, FilesReading,
    GIT_ACTIONS, NextTry, OutputKind, PhaseStanding, RunStanding, WRITING, WRITTEN_AS_IT_RUNS,
    WorkField, WorkSheet, WorktreeAt, action_label, phase_label,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{GitActionErrorKind, GitActionPhase, GitStackedAction, WorkingTreeChange};

use super::parts::{self, BRANCH_ICON, MARGIN, Sheet, act, choice, heading};
use super::{DrawnPlan, WorkAct, does};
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
pub(crate) const BASES_KEY: &str = "git-bases";
pub(crate) const BASE_KEY: &str = "git-base";
pub(crate) const ALL_FILES_KEY: &str = "git-files-all";
pub(crate) const CHOSEN_FILES_KEY: &str = "git-files-chosen";
pub(crate) const FILES_KEY: &str = "git-files";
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
/// How tall a file's line stands.
const FILE_LINE: f32 = 20.0;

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

/// The key of what takes `branch` as the one to merge into.
pub(crate) fn base_key(branch: &str) -> String {
    format!("git-base-{branch}")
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
            run_foot(window, run, at, kit),
        ),
        None => (
            set_out(window, &reading, kit),
            begin_foot(window, &reading, kit),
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
        // One begun stands shorter than what began it, so a second press there may fall outside.
        shut_outside: !work.run(at).is_some_and(ActionRun::is_under_way),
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
        body = body.child(parts::boxed(StatusRole::Warning, refusal, REFUSAL_KEY, kit));
    }
    let commits = reading.action.commits();
    let opens = reading.action.creates_pull_request();
    if commits || opens {
        let ticked = theme::checkbox_kit(kit);
        let mut options = row().w_full().min_w(0.0).gap(18.0).flex_wrap().center_y();
        if commits {
            options = options.child(
                Checkbox::new(reading.makes_branch)
                    .label("Create feature branch")
                    .on_toggle_tx(does(WorkAct::FeatureBranch))
                    .build(&ticked)
                    .key(BRANCH_KEY),
            );
        }
        if opens {
            options = options
                .child(
                    Checkbox::new(reading.draft)
                        .label("Draft pull request")
                        .on_toggle_tx(does(WorkAct::Draft))
                        .build(&ticked)
                        .key(DRAFT_KEY),
                )
                .child(base(window, reading, kit));
        }
        body = body.child(options);
        if opens {
            body = body.children(bases(reading, kit));
        }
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

/// The branch to merge into, which left blank is the one its branch was made from.
fn base(window: &Window, reading: &ActionsReading<'_>, kit: &Kit) -> El {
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
        )
}

/// The branches known to be there that the one to merge into may be, each taken by a press.
fn bases(reading: &ActionsReading<'_>, kit: &Kit) -> Option<El> {
    if reading.base_suggestions.is_empty() {
        return None;
    }
    let mut line = row()
        .key(BASES_KEY)
        .role("group")
        .label("Branches to merge into")
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .flex_wrap()
        .center_y()
        .child(said::quiet("Merge into", kit));
    for branch in &reading.base_suggestions {
        let chip = row()
            .px(7.0)
            .py(3.0)
            .max_w(220.0)
            .radius(kit.radius.sm)
            .border(1.0, kit.c.border_base)
            .child(
                text(branch.clone())
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .truncate()
                    .min_w(0.0),
            );
        line = line.child(
            kit.interactive(chip)
                .key(base_key(branch))
                .role("button")
                .label(format!("Merge into {branch}"))
                .help(branch.clone())
                .focusable(true)
                .on_press(does(WorkAct::Base(branch.clone()))),
        );
    }
    Some(line)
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

/// What was done to a file, and which it is.
fn file_line(change: WorkingTreeChange, path: &str, kit: &Kit) -> [El; 2] {
    let (letter, word) = change_word(change);
    [
        text(letter)
            .font(kit.ty.mono)
            .color(kit.c.text_muted)
            .role("img")
            .label(word)
            .help(word),
        text(path.to_owned())
            .font(kit.ty.small)
            .color(kit.c.text_base)
            .truncate()
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .help(path.to_owned()),
    ]
}

/// `count` files, scrolled past a few: each is drawn as it comes into view, so that however many there are every one of
/// them can be read. `named` says which each is and `line` draws it.
fn file_list(
    count: usize,
    named: impl Fn(usize) -> String + 'static,
    line: impl Fn(usize) -> El + 'static,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    col()
        .key(FILES_KEY)
        .role("group")
        .label("Files to commit")
        .w_full()
        .min_w(0.0)
        .max_h(FILES_HEIGHT)
        .px(8.0)
        .py(6.0)
        .radius(kit.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_muted)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .key("git-files-list")
                .w_full()
                .min_w(0.0)
                .growth(GrowthSpec::default())
                .virtual_rows(
                    count,
                    FILE_LINE,
                    move |_: &Window, at| Cow::Owned(named(at)),
                    move |_: &Window, at| line(at),
                ),
        )
}

fn file_row() -> El {
    row().w_full().min_w(0.0).h(FILE_LINE).gap(8.0).center_y()
}

/// `files`, every one of them committed.
fn listed(files: Arc<[ChangedFile]>, kit: &Kit) -> El {
    let (named, drawn) = (Arc::clone(&files), kit.clone());
    file_list(
        files.len(),
        // By its path as it is, which is all its own: two may be drawn alike.
        move |at| file_key(&named[at].path),
        move |at| {
            let file = &files[at];
            file_row().children(file_line(file.change, &file.shown(), &drawn))
        },
        kit,
    )
}

/// The key of the line what chooses the file `path` stands on.
pub(crate) fn line_key(path: &str) -> String {
    format!("git-line-{path}")
}

/// `total` files, each committed only where it is one of those `chosen`.
fn choosable(chosen: ChosenFiles, total: usize, kit: &Kit) -> El {
    let (named, drawn) = (chosen.clone(), theme::checkbox_kit(kit));
    file_list(
        total,
        move |at| line_key(named.path(at).unwrap_or_default()),
        move |at| {
            let Some(file) = chosen.row(at) else {
                return file_row();
            };
            file_row()
                .child(
                    Checkbox::new(file.selected)
                        .label(file.shown.clone())
                        .hide_label()
                        .on_toggle_tx(does(WorkAct::File(file.path.clone())))
                        .build(&drawn)
                        .key(file_key(&file.path)),
                )
                .children(file_line(file.change, &file.shown, &drawn))
        },
        kit,
    )
}

/// What is to be committed: everything changed, or only the files chosen, each listed either way.
fn files_to_commit(files: &FilesReading, kit: &Kit) -> El {
    let chosen = files.chosen.as_ref();
    let turn = |words: String, on: bool, key: &'static str| {
        let chip = choice(words, on, key, WorkAct::Files, kit);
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
                Some(chosen) => format!("Selected ({}/{})", chosen.count, files.total),
                None => "Selected…".to_owned(),
            },
            chosen.is_some(),
            CHOSEN_FILES_KEY,
        ));
    let list = match chosen {
        Some(chosen) => choosable(chosen.clone(), files.total, kit),
        None => listed(files.changed.clone(), kit),
    };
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

/// How much of one step is said in the foot, in characters: past that it says where the rest is, so that no words
/// however long leave it without room.
const STEP_CHARS: usize = 320;

/// `step` as the foot says it, whole but where it is longer than anybody reads there.
fn step_words(step: &str) -> String {
    let mut letters = step.chars();
    let said = letters.by_ref().take(STEP_CHARS).collect::<String>();
    if letters.next().is_none() {
        return said;
    }
    format!("{}… (the rest of it is above)", said.trim_end())
}

/// Everything `plan` does, a line for each step, telling the window as all of it stands on the screen.
fn planned(held: &DrawnPlan, kit: &Kit) -> El {
    let mut steps = col()
        .role("list")
        .label("What this does")
        .w_full()
        .min_w(0.0)
        .gap(4.0);
    for (place, step) in held.plan.steps().iter().enumerate() {
        let words = step_words(step);
        steps = steps.child(
            row()
                .key(format!("git-step-{place}"))
                .role("listitem")
                .label(words.clone())
                .w_full()
                .min_w(0.0)
                .gap(8.0)
                .child(
                    text(format!("{}.", place + 1))
                        .font(kit.ty.small)
                        .color(kit.c.text_muted)
                        .w(12.0)
                        .a11y_hidden(),
                )
                .child(
                    text(words)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_base)
                        .wrap_anywhere()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                ),
        );
    }
    let number = held.number;
    // Keyed by the plan, so each is reported as it comes to stand there whole.
    el().key(PLAN_KEY).w_full().min_w(0.0).child(
        steps.key(format!("git-plan-{number}")).on_intersection(
            IntersectionSpec::new().thresholds(&[0.0, 0.999]),
            move |window: &mut Window, seeing, tx| {
                window.plan_seen(number, seeing.intersection_ratio >= 0.999, tx);
            },
        ),
    )
}

/// Whether the window has room for a foot saying all of the plan numbered `number`, by what one drawn of it was measured to need: none
/// where none has been drawn at this width yet, which has one drawn to be measured.
pub(crate) fn has_room(window: &Window, number: u64) -> Option<bool> {
    #[cfg(any(test, debug_assertions))]
    if window.pr.small_preview {
        return Some(false);
    }
    let [width, height] = window.viewport;
    let (of, at, needs) = window.pr.foot?;
    (of == number && at == width).then_some(needs + HEAD + LEAST_BODY + 2.0 * MARGIN <= height)
}

/// The foot: `plan` whole, the room kept for what an act came to, and `acts`; or, in a window with no room for the
/// plan, that.
fn foot(
    window: &Window,
    held: Option<&DrawnPlan>,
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
    let number = held.map(|held| held.number);
    if number.is_some_and(|number| has_room(window, number) == Some(false)) {
        return built
            .key("git-foot-small")
            .child(said::said(StatusRole::Warning, TOO_SMALL, kit).key(TOO_SMALL_KEY));
    }
    let notice = window.model.work().notice();
    let mut built = built
        .children(above)
        .children(held.map(|held| planned(held, kit)))
        .child(
            // As tall whatever it says, and scrolled where that is more.
            col()
                .key("git-notice-room")
                .w_full()
                .min_w(0.0)
                .h(NOTICE_ROOM)
                .scroll(ScrollSpec::default())
                .children(notice.map(|notice| {
                    row()
                        .w_full()
                        .min_w(0.0)
                        .child(parts::notice(notice, NOTICE_KEY, kit))
                })),
        )
        .child(acts(held.is_some()));
    if let Some(number) = number {
        built = built.on_layout(move |window: &mut Window, rect| {
            let measured = Some((number, window.viewport[0], rect[3]));
            if window.pr.foot != measured {
                window.pr.foot = measured;
            }
        });
    }
    built
}

fn begin_foot(window: &Window, reading: &ActionsReading<'_>, kit: &Kit) -> El {
    let phases = steps(
        reading
            .phases
            .iter()
            .map(|phase| (*phase, PhaseStanding::Waiting)),
        kit,
    );
    foot(
        window,
        window.pr.plan.as_deref(),
        Vec::new(),
        |may| {
            row()
                .w_full()
                .gap(8.0)
                .flex_wrap()
                .justify_end()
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
        body = body.child(parts::boxed(role, &words, ERROR_KEY, kit));
        // Its words may be put right before it is tried again, those of what it did already being spent.
        let left = |phase: GitActionPhase| {
            run.phases()
                .iter()
                .any(|step| step.phase == phase && step.standing != PhaseStanding::Done)
        };
        let files = window
            .pr
            .plan
            .as_ref()
            .map(|held| held.plan.files())
            .unwrap_or_default();
        if !files.is_empty() {
            body = body.child(
                col()
                    .w_full()
                    .min_w(0.0)
                    .gap(6.0)
                    .child(heading("Files to commit", kit))
                    .child(listed(files, kit)),
            );
        }
        if let Some((_, standing)) = &reading.message
            && left(GitActionPhase::Commit)
        {
            body = body.child(message(window, standing, false, kit));
        }
        if let Some((_, _, standing)) = &reading.pull_request
            && left(GitActionPhase::Pr)
        {
            body = body
                .child(base(window, reading, kit))
                .children(bases(reading, kit))
                .child(pull_request(window, standing, None, false, kit));
        }
    }
    body
}

fn run_foot(window: &Window, run: &ActionRun, at: &WorktreeAt, kit: &Kit) -> El {
    let work = window.model.work();
    let line = || row().w_full().gap(8.0).flex_wrap().justify_end().center_y();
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
                Vec::new(),
                |_| {
                    // Where what began it, or tried it again, was pressed nothing is, so that a second press there
                    // stops nothing.
                    row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(
                            Button::new(if stopping { "Stopping…" } else { "Cancel action" })
                                .variant(ButtonVariant::Danger)
                                .control_size(ControlSize::Small)
                                .disabled(stopping)
                                .on_press(does(WorkAct::Stop))
                                .build(kit)
                                .key(STOP_KEY),
                        )
                        .child(act("Hide", ButtonVariant::Ghost, "git-hide", WorkAct::Close, kit))
                        .child(quiet(
                            "Closing this leaves it running. What it did stays done if you stop it.",
                        ))
                },
                kit,
            )
        }
        RunStanding::Finished => foot(
            window,
            None,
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
            let held = window.pr.plan.as_deref();
            let next = work.next_try(at);
            let refusal = work.retry_refusal(at).filter(|_| held.is_none());
            foot(
                window,
                held,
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
