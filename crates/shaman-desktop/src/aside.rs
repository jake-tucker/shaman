//! The Aside: the pane on the window's far side, beneath the band, which stands on the Landing too. It holds the
//! Subagents Section and, under it, the Changes Section, each headed by its name and how many it counts.
//!
//! On the Landing both stand empty, each saying `"None yet"`. From the first Prompt the Subagents Section holds the
//! Session's own entry, the Provisional Session's until the Server answers and then the Session's, under one key
//! ([`OWN_ENTRY`]), until its per-tree subscription delivers the full tree. Once the tree arrives, the Section lists
//! the top-level Session first, then every Subagent depth-first — a Sidekick's as any Session's — highlighting the
//! open Session and offering Stop in a secondary-press menu on every working stoppable entry. An entry living on another Server
//! or working in another Workspace than its spawner names where on a line of its own, `[Remote · ]Workspace`, and the
//! top-level entry names its own Workspace wherever any Subagent of the tree works elsewhere. One on a Server this
//! Client holds no Pairing with says so and opens nothing; one whose Remote does not answer is dimmed and inert.
//!
//! The Aside is one unified list across its Sections: when it holds focus, list keys (`↑`/`↓`, plus `⌃N`/`⌃P` on a
//! Mac alone) walk every entry across both Sections, `Return` opens, `X` stops a working stoppable entry without
//! asking first, and `Esc` returns focus to the composer (or Subagent bar).

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rune::{
    El, Key, KeyEvent, PointerPress, PopupItem, PopupMenu, ScrollSpec, Tx, col, el, row, text,
};
use rune_kit::{Kit, Loader};
use shaman_client_model::changes::{ChangedFile, ChangesReading, FileChangeMark};
use shaman_client_model::header::INITIALISING_TITLE;
use shaman_client_model::keys::{FocusedSurface, KeySurface};
use shaman_client_model::model_picker::ModelPicker;
use shaman_client_model::pairings::Reach;
use shaman_client_model::remotes::RemoteRenames;
use shaman_client_model::sidebar::words::working_duration;
use shaman_client_model::status::{StatusRole, WorkStanding};
use shaman_client_model::subagent_picker::AsideItemKey;
use shaman_client_model::subagent_tree::{SubagentTreeReading, SubagentTreeStatus, TreeEntry};
use shaman_client_model::transcript::humanized_duration;
use shaman_client_model::working::model_named;
use shaman_protocol::{
    ActivityStatus, ModelId, ProviderId, SessionReference, SessionTimestamp, SubagentTreeEntry,
    Waiting,
};

use crate::chords::list_step;
use crate::composer::bare;
use crate::diff_sheet;
use crate::icons;
use crate::place::DrawnPlace;
use crate::subagent::{STOP_LABEL, SUBAGENTS_LABEL, is_stop_key};
use crate::theme;
use crate::transcript::mark;
use crate::whole_window::ServerStanding;
use crate::window::Window;

pub(crate) mod context;

/// Each Section the Aside holds, in the order it holds them: its key and its default name.
pub(crate) const SECTIONS: [(&str, &str); 2] = [
    ("aside-subagents", SUBAGENTS_LABEL),
    ("aside-changes", "Changes"),
];

/// What a Section with nothing in it says.
pub(crate) const NONE_YET: &str = "None yet";

/// The key of the Session's stand-in entry in the Subagents Section before its tree arrives.
pub(crate) const OWN_ENTRY: &str = "aside-own-session";

/// What a settled entry says in place of its time while Monitoring.
const MONITORING: &str = "monitoring";

/// What an entry whose Remote does not answer says in place of its Model and time.
pub(crate) const NOT_ANSWERING: &str = "not answering";

/// The key of one entry in the Subagents Section, keyed by its Session id.
pub(crate) fn entry_key(reference: &SessionReference) -> String {
    format!("aside-session-{}", reference.session_id)
}

/// The key of the line naming where an entry in the Subagents Section works, where it names one.
pub(crate) fn place_key(reference: &SessionReference) -> String {
    format!("{}-place", entry_key(reference))
}

/// The key of the detail line of an entry in the Subagents Section: its Agent's name and Model, or why it cannot be
/// reached, with how its work stands.
pub(crate) fn detail_key(reference: &SessionReference) -> String {
    format!("{}-detail", entry_key(reference))
}

/// Secondary-press menu item on a working stoppable entry in the Subagents Section.
pub(crate) const STOP_SUBAGENT: (&str, &str) = ("stop-subagent", STOP_LABEL);

/// The key of the `"Needs intervention"` marker on an entry in the Subagents Section.
pub(crate) fn intervention_key(reference: &SessionReference) -> String {
    format!("aside-session-{}-needs-intervention", reference.session_id)
}

/// Secondary-press menu items on a Changes Section entry.
pub(crate) const COPY_PATH: (&str, &str) = ("copy-path", "Copy path");
pub(crate) const SHOW_IN_TRANSCRIPT: (&str, &str) = ("show-in-transcript", "Show in transcript");

/// Aside vertical layout metrics, in points, used both to lay out the Aside and
/// to share its available height between its two Sections.
const ASIDE_PAD: f32 = 8.0;
const ASIDE_GAP: f32 = 14.0;
const ASIDE_RULE_H: f32 = 1.0;
const SECTION_GAP: f32 = 0.0;

/// The key of one entry in the Changes Section, keyed by the file's path.
pub(crate) fn change_entry_key(path: &Path) -> String {
    format!("aside-change-{}", path.to_string_lossy())
}

/// The key of the added/deleted mark on one entry in the Changes Section.
pub(crate) fn change_mark_key(path: &Path) -> String {
    format!("{}-mark", change_entry_key(path))
}

/// The key of a Section's independent scroll viewport.
pub(crate) fn section_scroll_key(section_key: &str) -> String {
    format!("{section_key}-scroll")
}

/// Measured heights of the Aside and its two Sections' headers and bodies,
/// used to share the Aside's height by need (spec E3).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct AsideLayout {
    pub(crate) aside_h: f32,
    pub(crate) subagents_header_h: f32,
    pub(crate) subagents_body_h: f32,
    pub(crate) changes_header_h: f32,
    pub(crate) changes_body_h: f32,
}

/// Computes optional height caps `(subagents_cap, changes_cap)` for two
/// Sections sharing `avail` points of height (spec E3):
/// - If both fit (`need_a + need_b <= avail`), neither is capped.
/// - If together they overflow and one needs at most half, that one keeps its
///   natural height (`None`) and the other scrolls in the rest (`avail - other`).
/// - If both need more than half, each gets half (`avail / 2`) and scrolls on
///   its own.
pub(crate) fn aside_section_caps(
    avail: f32,
    need_a: f32,
    need_b: f32,
) -> (Option<f32>, Option<f32>) {
    let avail = avail.max(0.0);
    let need_a = need_a.max(0.0);
    let need_b = need_b.max(0.0);
    if avail <= 0.0 || need_a + need_b <= avail {
        return (None, None);
    }
    let half = avail * 0.5;
    if need_a <= half {
        (None, Some((avail - need_a).max(0.0)))
    } else if need_b <= half {
        (Some((avail - need_b).max(0.0)), None)
    } else {
        (Some(half), Some(half))
    }
}

/// Which of the Aside's two Sections a measurement or shell belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SectionKind {
    Subagents,
    Changes,
}

impl SectionKind {
    fn key(self) -> &'static str {
        match self {
            Self::Subagents => SECTIONS[0].0,
            Self::Changes => SECTIONS[1].0,
        }
    }
}

/// Maximum number of recently visited sessions kept in the Aside Changes cache.
const CHANGES_CACHE_CAP: usize = 64;

/// Per-session cache and held Changes list so switching sessions keeps the Changes section
/// mounted without collapsing to blank during the in-flight attach gap.
#[derive(Clone, Debug, Default)]
pub(crate) struct AsideChangesState {
    session: Option<SessionReference>,
    held: Option<Vec<ChangedFile>>,
    cache: Vec<(SessionReference, Vec<ChangedFile>)>,
}

impl AsideChangesState {
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        if let Some(session) = &mut self.session {
            renames.apply_reference(session);
        }
        for (session, _) in &mut self.cache {
            renames.apply_reference(session);
        }
    }

    fn cached(&self, session: &SessionReference) -> Option<&Vec<ChangedFile>> {
        self.cache
            .iter()
            .rev()
            .find(|(key, _)| key == session)
            .map(|(_, entries)| entries)
    }

    fn cache_upsert(&mut self, session: SessionReference, entries: Vec<ChangedFile>) {
        if let Some(pos) = self.cache.iter().position(|(key, _)| *key == session) {
            self.cache.remove(pos);
        }
        self.cache.push((session, entries));
        if self.cache.len() > CHANGES_CACHE_CAP {
            self.cache.remove(0);
        }
    }

    fn switch_session(&mut self, session: Option<SessionReference>) {
        self.session = session;
        match self.session.clone() {
            None => self.held = None,
            Some(next) => {
                if let Some(cached) = self.cached(&next).cloned() {
                    self.held = Some(cached);
                }
            }
        }
    }

    fn record_live(&mut self, entries: Vec<ChangedFile>) {
        if let Some(route) = self.session.clone() {
            self.cache_upsert(route, entries.clone());
        }
        self.held = Some(entries);
    }
}

/// What the window holds for the Aside's live duration ticks, measured Section
/// heights, Changes cache, and Context & Cost disclosure state.
#[derive(Clone, Debug, Default)]
pub(crate) struct AsideState {
    pub(crate) ticked_at: Option<f64>,
    pub(crate) shows_live_work: Cell<bool>,
    pub(crate) layout: AsideLayout,
    pub(crate) changes: AsideChangesState,
    pub(crate) context: context::AsideContextState,
}

impl AsideState {
    pub(crate) fn rename_origins(&mut self, renames: &RemoteRenames) {
        self.changes.rename_origins(renames);
        self.context.rename_origins(renames);
    }
    fn note(slot: &mut f32, value: f32) {
        if (*slot - value).abs() > 0.5 {
            *slot = value;
        }
    }

    fn note_aside_height(&mut self, height: f32) {
        Self::note(&mut self.layout.aside_h, height);
    }

    fn note_header_height(&mut self, kind: SectionKind, height: f32) {
        match kind {
            SectionKind::Subagents => Self::note(&mut self.layout.subagents_header_h, height),
            SectionKind::Changes => Self::note(&mut self.layout.changes_header_h, height),
        }
    }

    fn note_body_height(&mut self, kind: SectionKind, height: f32) {
        match kind {
            SectionKind::Subagents => Self::note(&mut self.layout.subagents_body_h, height),
            SectionKind::Changes => Self::note(&mut self.layout.changes_body_h, height),
        }
    }
}

/// One focusable entry across the Aside's Sections, in drawn order.
#[derive(Clone, Debug)]
enum AsideEntry {
    Session {
        reference: SessionReference,
        can_open: bool,
        can_stop: bool,
    },
    ChangedFile {
        path: PathBuf,
        can_open: bool,
    },
}

impl AsideEntry {
    fn key(&self) -> AsideItemKey {
        match self {
            Self::Session { reference, .. } => AsideItemKey::Session(reference.clone()),
            Self::ChangedFile { path, .. } => AsideItemKey::ChangedFile(path.clone()),
        }
    }

    fn scroll_target(&self) -> (String, String) {
        match self {
            Self::Session { reference, .. } => {
                (section_scroll_key(SECTIONS[0].0), entry_key(reference))
            }
            Self::ChangedFile { path, .. } => {
                (section_scroll_key(SECTIONS[1].0), change_entry_key(path))
            }
        }
    }
}

/// Collects every focusable entry across both Aside Sections in drawn order.
fn unified_entries(window: &Window) -> Vec<AsideEntry> {
    let mut items = Vec::new();
    let Some(open) = window.model.open().route() else {
        return items;
    };
    if let Some(tree) = window.model.subagent_tree().tree_for(open) {
        let top_ref = tree.top_level_reference();
        items.push(AsideEntry::Session {
            reference: top_ref,
            can_open: true,
            can_stop: false,
        });
        for entry in tree.depth_first() {
            let subagent = entry.node;
            let reachable = tree.reference_to(subagent.origin.as_deref(), subagent.session_id);
            let can_open = reachable.is_some() && !subagent.unanswered;
            let working = !subagent.unanswered && subagent.status == ActivityStatus::Active;
            let reference = reachable.unwrap_or_else(|| {
                SessionReference::new(tree.origin().clone(), subagent.session_id)
            });
            let can_stop = working && can_open && window.model.entry_offers_stop(&reference);
            items.push(AsideEntry::Session {
                reference,
                can_open,
                can_stop,
            });
        }
    }
    for file in window.model.changed_files().entries() {
        items.push(AsideEntry::ChangedFile {
            path: file.path.clone(),
            can_open: file.can_open,
        });
    }
    items
}

/// The Aside's contents: its Sections, one under another, sharing the Aside's
/// height by need, wrapped in a single focusable container whose keys walk
/// every entry across both Sections as one list.
pub(crate) fn view(window: &Window, kit: &Kit) -> El {
    let [(_, default_name), (_, changes_name)] = SECTIONS;
    let layout = window.aside_state.layout;
    let outer_h = if layout.aside_h > 0.0 {
        layout.aside_h
    } else {
        (window.viewport[1] - crate::window::BAND).max(0.0)
    };
    let context_el = context::view(window, kit);
    let context_reserved = if context_el.is_some() {
        window.aside_state.context.section_h + 2.0 * ASIDE_GAP + ASIDE_RULE_H
    } else {
        0.0
    };
    let avail =
        (outer_h - 2.0 * ASIDE_PAD - 2.0 * ASIDE_GAP - ASIDE_RULE_H - context_reserved).max(0.0);
    let need_sub = if layout.subagents_header_h > 0.0 {
        layout.subagents_header_h + SECTION_GAP + layout.subagents_body_h
    } else {
        0.0
    };
    let need_chg = if layout.changes_header_h > 0.0 {
        layout.changes_header_h + SECTION_GAP + layout.changes_body_h
    } else {
        0.0
    };
    let (cap_sub, cap_chg) = aside_section_caps(avail, need_sub, need_chg);

    let (subagents_el, live) = subagents_section(window, default_name, cap_sub, kit);
    let shown = window.panes.aside.is_open();
    window.aside_state.shows_live_work.set(live && shown);
    let changes_el = changes_section(window, changes_name, cap_chg, kit);

    let active_descendant = window
        .aside_focused
        .then(|| window.model.aside_focus().focused())
        .flatten()
        .map(|item| match item {
            AsideItemKey::Session(reference) => entry_key(reference),
            AsideItemKey::ChangedFile(path) => change_entry_key(path),
        });

    let mut container = col()
        .key("aside")
        // `SplitView` already gives `inspector-pane` the region landmark for F6; using `group` here avoids a
        // duplicate nested landmark that would trap Shift+F6 on the Aside.
        .role("group")
        .label("Aside")
        .focusable(true)
        .w_full()
        .h_full()
        .min_h(0.0)
        .padding(ASIDE_PAD)
        .gap(ASIDE_GAP)
        .on_layout(|window: &mut Window, rect| {
            window.aside_state.note_aside_height(rect[3]);
        })
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.surface_entered_from_view(FocusedSurface::Aside);
            } else {
                window.surface_left_from_view(FocusedSurface::Aside);
            }
        })
        .on_press(|window: &mut Window, tx: &mut Tx| window.focus_aside(tx))
        .on_key_preview(handle_key)
        // Registers this list container as owning its keyboard so Tab visits it even with macOS Full Keyboard Access off.
        .on_key(|_: &mut Window, _, _| false);
    if let Some(context_el) = context_el {
        container = container.child(context_el).child(
            el().key("aside-context-divider")
                .w_full()
                .h(ASIDE_RULE_H)
                .fill(kit.c.border_muted)
                .a11y_hidden(),
        );
    }
    container = container
        .child(subagents_el)
        .child(
            el().key("aside-subagents-divider")
                .w_full()
                .h(ASIDE_RULE_H)
                .fill(kit.c.border_muted)
                .a11y_hidden(),
        )
        .child(changes_el);
    if let Some(active) = active_descendant {
        container = container.active_descendant(active);
    }
    container
}

/// Resolves the Changes entries to draw for the current open route:
/// - Live entries when hydrated (`ChangesReading::Ready`).
/// - Per-session cached entries or held entries from the previous session while switching routes.
/// - `None` (blank body, no count) when opening a first session from the Landing or when blocked.
fn resolved_changes(window: &Window) -> Option<(Vec<ChangedFile>, bool)> {
    match window.model.changed_files() {
        ChangesReading::Ready(entries) => Some((entries, true)),
        ChangesReading::AwaitingTranscript => {
            let route = window.model.open().route()?;
            if window.model.open().opening_error().is_some()
                || window.model.open().waiting_for_remote().is_some()
            {
                return None;
            }
            if let Some(cached) = window.aside_state.changes.cached(route) {
                return Some((cached.clone(), false));
            }
            window
                .aside_state
                .changes
                .held
                .clone()
                .map(|entries| (entries, false))
        }
    }
}

/// Draws the Changes Section for the open Session: the files its own made File
/// Changes touched, most recently changed first.
fn changes_section(window: &Window, name: &'static str, cap: Option<f32>, kit: &Kit) -> El {
    match resolved_changes(window) {
        None => section_shell(SectionKind::Changes, name, None, 0, el(), cap, kit),
        Some((entries, _)) if entries.is_empty() => {
            empty_section(SectionKind::Changes, name, cap, kit)
        }
        Some((entries, is_live)) => {
            let focused_key = window
                .aside_focused
                .then(|| window.model.aside_focus().focused())
                .flatten();
            let mut list = col().key("aside-changes-list").w_full().min_w(0.0);
            for entry in &entries {
                let is_focused =
                    focused_key == Some(&AsideItemKey::ChangedFile(entry.path.clone()));
                list = list.child(changed_file_row(entry, is_focused, is_live, kit));
            }
            section_shell(
                SectionKind::Changes,
                name,
                Some(entries.len()),
                0,
                list,
                cap,
                kit,
            )
        }
    }
}

/// One two-line entry in the Changes Section:
/// - Line 1: file-change icon, file name, optional added/deleted badge, summed `+added -removed`.
/// - Line 2: dimmed directory indented beneath the file name (kept at one-line height when empty
///   at the Workspace's root so every entry has the same height).
fn changed_file_row(entry: &ChangedFile, is_focused: bool, is_live: bool, kit: &Kit) -> El {
    let c = &kit.c;
    let key = change_entry_key(&entry.path);
    let icon_color = match entry.mark {
        Some(FileChangeMark::Added) => c.success.icon,
        Some(FileChangeMark::Deleted) => c.danger.icon,
        None => c.icon_muted,
    };

    let mut line1 = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(icons::glyph(
            shaman_icons::activity::FILE_CHANGE,
            12.0,
            icon_color,
        ))
        .child(
            row().grow(1.0).min_w(0.0).child(
                text(entry.file_name.clone())
                    .key(format!("{key}-name"))
                    .font(kit.ty.ui)
                    .color(c.text_base)
                    .truncate(),
            ),
        );
    if let Some(mark) = entry.mark {
        line1 = line1.child(diff_sheet::file_mark_badge(
            mark,
            change_mark_key(&entry.path),
            kit,
        ));
    }
    if let Some(counts) = entry.counts
        && counts.is_nonzero()
    {
        line1 = line1.child(
            diff_sheet::diff_counts(counts.added, counts.removed, kit).key(format!("{key}-counts")),
        );
    }

    let dir_empty = entry.directory.is_empty();
    let mut dir_text = text(if dir_empty {
        " ".to_owned()
    } else {
        entry.directory.clone()
    })
    .key(format!("{key}-dir"))
    .font(kit.ty.small)
    .color(c.text_faint)
    .truncate_head()
    .min_w(0.0);
    if dir_empty {
        dir_text = dir_text.a11y_hidden();
    }
    let line2 = row().w_full().min_w(0.0).pl(18.0).child(dir_text);

    let mut inner = col()
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(5.0)
        .gap(1.0)
        .radius(kit.radius.sm)
        .child(line1)
        .child(line2);
    if is_focused {
        inner = inner.border(1.0, c.border_focus);
    }

    let copy_path = entry.path.to_string_lossy().into_owned();
    let latest_activity = entry.latest_activity_id();
    let on_secondary = move |_window: &mut Window, press: PointerPress, tx: &mut Tx| {
        if !is_live {
            return;
        }
        let copy_path = copy_path.clone();
        let menu = PopupMenu::new()
            .item(PopupItem::new(COPY_PATH.0, COPY_PATH.1))
            .item(PopupItem::new(SHOW_IN_TRANSCRIPT.0, SHOW_IN_TRANSCRIPT.1));
        tx.popup_menu(
            menu,
            press,
            move |window: &mut Window, picked, tx| match picked {
                Some(id) if id == COPY_PATH.0 => {
                    window.services.clipboard.copy(tx, copy_path.clone());
                }
                Some(id) if id == SHOW_IN_TRANSCRIPT.0 => {
                    window.reveal_activity_in_transcript(latest_activity, tx);
                }
                _ => {}
            },
        );
    };

    if entry.can_open {
        let open_path = entry.path.clone();
        kit.interactive(inner)
            .key(key)
            .role("button")
            .label(entry.spoken())
            .focus_selected(is_focused)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window| {
                if is_live {
                    window.open_file_diff_sheet(open_path.clone());
                }
            })
            .on_secondary_press(on_secondary)
    } else {
        inner
            .key(key)
            .role("listitem")
            .label(entry.spoken())
            .focus_selected(is_focused)
            .on_secondary_press(on_secondary)
    }
}

/// Draws the Subagents Section.
/// Answers the built element and whether any entry ticks a live duration.
fn subagents_section(
    window: &Window,
    default_name: &'static str,
    cap: Option<f32>,
    kit: &Kit,
) -> (El, bool) {
    let c = &kit.c;
    // Landing: empty.
    if window.model.open().route().is_none() {
        if let Some(claimed) = crate::landing::claimed(window) {
            let header = window.model.header_of(window.model.outlook(), &claimed);
            return (
                section_shell(
                    SectionKind::Subagents,
                    default_name,
                    Some(0),
                    0,
                    stand_in_entry(header.title, header.title_pending, kit),
                    cap,
                    kit,
                ),
                false,
            );
        }
        return (
            empty_section(SectionKind::Subagents, default_name, cap, kit),
            false,
        );
    }

    let open = window.model.open().route().expect("route checked above");
    let status = window.model.subagent_tree().status(open, Instant::now());
    match status {
        SubagentTreeStatus::Ready(tree) => {
            let count = tree.entry_count();
            let working = tree.working_count();
            let now = window.session_clock.now();
            let focused_key = window
                .aside_focused
                .then(|| window.model.aside_focus().focused())
                .flatten();

            let mut list = col().key("aside-subagents-list").w_full().min_w(0.0);
            let mut any_live = false;

            let top_ref = tree.top_level_reference();
            let (top_el, top_live) = top_level_row(
                window,
                tree,
                &top_ref,
                *open == top_ref,
                focused_key == Some(&AsideItemKey::Session(top_ref.clone())),
                now,
                kit,
            );
            any_live |= top_live;
            list = list.child(top_el);

            for entry in tree.depth_first() {
                let subagent = entry.node;
                let reference = tree
                    .reference_to(subagent.origin.as_deref(), subagent.session_id)
                    .unwrap_or_else(|| {
                        SessionReference::new(tree.origin().clone(), subagent.session_id)
                    });
                let is_open = *open == reference;
                let is_focused = focused_key == Some(&AsideItemKey::Session(reference.clone()));
                let (row_el, row_live) = subagent_row(
                    window, tree, &entry, subagent, &reference, is_open, is_focused, now, kit,
                );
                any_live |= row_live;
                list = list.child(row_el);
            }

            (
                section_shell(
                    SectionKind::Subagents,
                    default_name,
                    Some(count),
                    working,
                    list,
                    cap,
                    kit,
                ),
                any_live,
            )
        }
        SubagentTreeStatus::Arriving { loading } => {
            // Stand in with the open Session's own entry so Provisional -> real
            // Session replaces in place without shifting layout.
            if let Some((title, title_pending)) = own_entry_title(window) {
                return (
                    section_shell(
                        SectionKind::Subagents,
                        default_name,
                        Some(0),
                        0,
                        stand_in_entry(title, title_pending, kit),
                        cap,
                        kit,
                    ),
                    false,
                );
            }
            let body = if loading {
                row().w_full().px(8.0).child(
                    text("Loading")
                        .key("aside-subagents-loading")
                        .font(kit.ty.small)
                        .color(c.text_muted),
                )
            } else {
                el()
            };
            (
                section_shell(
                    SectionKind::Subagents,
                    default_name,
                    None,
                    0,
                    body,
                    cap,
                    kit,
                ),
                false,
            )
        }
        SubagentTreeStatus::Failed(message) => {
            let body = row().w_full().px(8.0).child(
                text(format!("Error: Could not load subagents: {message}"))
                    .key("aside-subagents-error")
                    .font(kit.ty.small)
                    .color(c.danger.fg)
                    .wrap()
                    .min_w(0.0),
            );
            (
                section_shell(
                    SectionKind::Subagents,
                    default_name,
                    None,
                    0,
                    body,
                    cap,
                    kit,
                ),
                false,
            )
        }
        SubagentTreeStatus::Gone => (
            section_shell(
                SectionKind::Subagents,
                default_name,
                None,
                0,
                el(),
                cap,
                kit,
            ),
            false,
        ),
    }
}

/// The open Session's Title and pending-title state for the stand-in entry before the tree lands.
fn own_entry_title(window: &Window) -> Option<(String, bool)> {
    let model = &window.model;
    model.open().route()?;
    if let Some(header) = model.session_header() {
        return Some((header.title, header.title_pending));
    }
    Some((
        model.listed_title().unwrap_or_default(),
        model.listed_title_pending(),
    ))
}

/// An empty Section saying `"None yet"`.
fn empty_section(kind: SectionKind, name: &'static str, cap: Option<f32>, kit: &Kit) -> El {
    let key = kind.key();
    let body = row().w_full().px(8.0).child(
        text(NONE_YET)
            .key(format!("{key}-none"))
            .font(kit.ty.small)
            .color(kit.c.text_faint),
    );
    section_shell(kind, name, Some(0), 0, body, cap, kit)
}

/// One Section frame: header (name, optional count, optional active count) over
/// an independently scrolling `body`.
fn section_shell(
    kind: SectionKind,
    name: &'static str,
    count: Option<usize>,
    working: usize,
    body: El,
    cap: Option<f32>,
    kit: &Kit,
) -> El {
    let key = kind.key();
    let c = &kit.c;
    let label = match (count, working) {
        (Some(count), w) if w > 0 => format!("{name} {count} ({w} active)"),
        (Some(count), _) => format!("{name} {count}"),
        (None, _) => name.to_owned(),
    };
    let mut name_and_count = row().gap(4.0).center_y().child(
        text(name)
            .key(format!("{key}-header"))
            .font(kit.ty.small_medium)
            .color(c.text_muted),
    );
    if let Some(count) = count {
        name_and_count = name_and_count.child(
            text(count.to_string())
                .key(format!("{key}-count"))
                .font(kit.ty.small_medium)
                .color(c.text_muted),
        );
    }
    let mut header = row()
        .key(format!("{key}-head"))
        .w_full()
        .px(8.0)
        .pb(6.0)
        .gap(6.0)
        .center_y()
        .role("heading")
        .label(label)
        .on_layout(move |window: &mut Window, rect| {
            window.aside_state.note_header_height(kind, rect[3]);
        })
        .child(name_and_count);
    if working > 0 {
        header = header.child(
            text(format!("({working} active)"))
                .key(format!("{key}-active"))
                .font(kit.ty.small_medium)
                .color(c.info.icon),
        );
    }

    let content = col()
        .w_full()
        .min_w(0.0)
        .on_layout(move |window: &mut Window, rect| {
            window.aside_state.note_body_height(kind, rect[3]);
        })
        .child(body);
    let mut viewport = col()
        .key(section_scroll_key(key))
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .child(content);
    if cap.is_some() {
        viewport = viewport.grow(1.0);
    }

    let mut shell = col()
        .key(key)
        .w_full()
        .min_w(0.0)
        .min_h(0.0)
        .gap(SECTION_GAP)
        .role("group")
        .label(name)
        .child(header)
        .child(viewport);
    if let Some(limit) = cap {
        shell = shell.h(limit);
    }
    shell
}

/// Fixed-width marker slot (`14.0` pts) on line 1 of an Aside tree entry so
/// titles line up at `14.0 + 6.0 = 20.0` whether or not a marker is drawn.
fn marker_slot(standing: Option<WorkStanding>, kit: &Kit) -> El {
    match standing {
        Some(standing) => row().w(14.0).justify_center().child(mark(standing, kit).0),
        None => el().w(14.0),
    }
}

/// The Session's stand-in entry before the tree arrives.
fn initialising_aside_title(key: String, kit: &Kit) -> El {
    row()
        .key(key)
        .grow(1.0)
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(Loader::new().size(11.0).color(kit.c.icon_muted).build(kit))
        .child(
            text(INITIALISING_TITLE)
                .font(kit.ty.ui)
                .color(kit.c.text_muted)
                .truncate()
                .min_w(0.0),
        )
}

fn stand_in_entry(title: String, title_pending: bool, kit: &Kit) -> El {
    let title_key = format!("{OWN_ENTRY}-title");
    let title_el = if title_pending {
        initialising_aside_title(title_key, kit)
    } else {
        text(title)
            .key(title_key)
            .font(kit.ty.ui)
            .color(kit.c.text_base)
            .truncate()
            .grow(1.0)
            .min_w(0.0)
    };
    row()
        .key(OWN_ENTRY)
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(5.0)
        .gap(6.0)
        .center_y()
        .radius(kit.radius.sm)
        .fill(kit.c.layer_03)
        .child(marker_slot(None, kit))
        .child(title_el)
}

/// The top-level Session's entry in the Subagents Section.
fn top_level_row(
    window: &Window,
    tree: &SubagentTreeReading,
    reference: &SessionReference,
    is_open: bool,
    is_focused: bool,
    now: SessionTimestamp,
    kit: &Kit,
) -> (El, bool) {
    let top = tree.top_level();
    let working = top.status == Some(ActivityStatus::Active);
    let time = work_time(
        working,
        top.worked_ms,
        top.own_working_since,
        top.monitoring_since.is_some(),
        now,
    );
    let waiting = top
        .waits()
        .filter(|_| window.model.is_origin_reachable(&reference.origin));
    let key = entry_key(reference);
    let c = &kit.c;

    let title_el = if top.title_pending {
        initialising_aside_title(format!("{key}-title"), kit)
    } else {
        text(top.title.clone())
            .key(format!("{key}-title"))
            .font(kit.ty.ui)
            .color(c.text_base)
            .truncate()
            .grow(1.0)
            .min_w(0.0)
    };
    let line1 = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(marker_slot(
            top.status.and_then(WorkStanding::of_status),
            kit,
        ))
        .child(title_el);

    let detail = session_detail_line(
        window.model.model_picker(),
        top.provider.as_ref(),
        top.model.as_ref(),
        top.status,
        waiting,
        time,
        reference,
        kit,
    );
    // Where any Subagent of the tree works elsewhere, the top-level entry names where it works itself, between its
    // Title and its Selection.
    let place = tree
        .top_level_spans_locations()
        .then(|| {
            crate::place::drawn(
                window,
                place_key(reference),
                &tree.top_level_location(),
                &Reach::Paired(tree.origin().clone()),
                kit,
            )
        })
        .flatten();
    let (content, place_spoken) = entry_content(line1, place, detail);

    let opens = reference.clone();
    let label = entry_spoken(&top.title, place_spoken.as_deref(), waiting, None);
    let row_el = selectable_row(
        key,
        label,
        0,
        is_open,
        is_focused,
        true,
        Some(opens),
        None,
        content,
        kit,
    );
    (row_el, working && top.own_working_since.is_some())
}

/// A Subagent's entry in the Subagents Section, indented by depth: its Marker
/// and Title, then its name and confirmed Model with its outcome, time or
/// `"Needs intervention"`, and a secondary-press menu offering Stop while
/// working and stoppable. Where it lives on another Server or works in another
/// Workspace than its spawner, a third line between the two names where,
/// subdued. One on a Server this Client holds no Pairing with says so in its
/// Model's place and opens nothing; one whose Remote does not answer is dimmed,
/// says so, and says nothing of its work.
#[allow(clippy::too_many_arguments)]
fn subagent_row(
    window: &Window,
    tree: &SubagentTreeReading,
    entry: &TreeEntry<'_>,
    subagent: &SubagentTreeEntry,
    reference: &SessionReference,
    is_open: bool,
    is_focused: bool,
    now: SessionTimestamp,
    kit: &Kit,
) -> (El, bool) {
    let c = &kit.c;
    let key = entry_key(reference);
    let depth = entry.depth() + 1;
    let reach = tree.entry_reach(subagent);
    let reachable = reach.origin().is_some();
    let not_paired = reach.not_paired();
    let working = !subagent.unanswered && subagent.status == ActivityStatus::Active;
    let time = (!subagent.unanswered)
        .then(|| {
            work_time(
                working,
                subagent.worked_ms,
                subagent.working_since,
                subagent.monitoring_since.is_some(),
                now,
            )
        })
        .flatten();
    let waiting = subagent
        .waits()
        .filter(|_| !subagent.unanswered && window.model.is_origin_reachable(&reference.origin));
    let can_open = reachable && !subagent.unanswered;
    let offers_stop = working && reachable && window.model.entry_offers_stop(reference);
    let stop_disabled = !window.model.can_stop_entry(reference);

    let title_str = if subagent.unanswered && subagent.title.trim().is_empty() {
        NOT_ANSWERING.to_owned()
    } else {
        subagent.title.clone()
    };

    let standing = (!subagent.unanswered)
        .then(|| WorkStanding::of_status(subagent.status))
        .flatten();
    let line1 = row()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .center_y()
        .child(marker_slot(standing, kit))
        .child(
            text(title_str.clone())
                .key(format!("{key}-title"))
                .font(kit.ty.ui)
                .color(if subagent.unanswered {
                    c.text_muted
                } else {
                    c.text_base
                })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );

    let mut line2 = row()
        .key(detail_key(reference))
        .w_full()
        .min_w(0.0)
        .pl(20.0)
        .gap(5.0)
        .center_y();
    let mut left_meta = Vec::new();
    if !subagent.name.is_empty() {
        left_meta.push(subagent.name.clone());
    }
    if subagent.unanswered {
        left_meta.push(NOT_ANSWERING.to_owned());
    } else if let Some(not_paired) = &not_paired {
        left_meta.push(not_paired.clone());
    } else if let Some(model) = &subagent.model {
        left_meta.push(model_named(model).to_owned());
    }
    line2 = line2.child(
        text(left_meta.join(" · "))
            .font(kit.ty.small)
            .color(c.text_faint)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if !subagent.unanswered
        && let Some((word, role)) = outcome_word(subagent.status)
    {
        line2 = line2.child(text(word).font(kit.ty.small).color(theme::role(kit, role)));
    }
    if let Some(slot) = right_slot(waiting, time, reference, kit) {
        line2 = line2.child(slot);
    }

    // One whose Remote does not answer keeps the place it was last known by.
    let place = tree.location_beneath_parent(subagent).and_then(|location| {
        crate::place::drawn(window, place_key(reference), &location, &reach, kit)
    });
    let (content, place_spoken) = entry_content(line1, place, line2);

    let label = entry_spoken(
        &title_str,
        place_spoken.as_deref(),
        waiting,
        if subagent.unanswered {
            Some(NOT_ANSWERING)
        } else {
            not_paired.as_deref()
        },
    );
    let stop_target = offers_stop.then(|| (reference.clone(), stop_disabled));
    let row_el = selectable_row(
        key,
        label,
        depth,
        is_open,
        is_focused,
        can_open,
        can_open.then(|| reference.clone()),
        stop_target,
        content,
        kit,
    );
    (row_el, working && subagent.working_since.is_some())
}

/// An entry's lines: its Title's, then the line naming where it works where it names one, then its detail line; and
/// what a screen reader is told of that place.
fn entry_content(title: El, place: Option<DrawnPlace>, detail: El) -> (El, Option<String>) {
    let content = col().grow(1.0).min_w(0.0).gap(1.0).child(title);
    let Some(DrawnPlace { line, spoken }) = place else {
        return (content.child(detail), None);
    };
    let content = content
        .child(row().w_full().min_w(0.0).pl(20.0).child(line))
        .child(detail);
    (content, Some(spoken))
}

/// The Provider / Model / outcome / right-slot detail line of the top-level
/// Session's entry.
#[allow(clippy::too_many_arguments)]
fn session_detail_line(
    picker: &ModelPicker,
    provider: Option<&ProviderId>,
    model: Option<&ModelId>,
    status: Option<ActivityStatus>,
    waiting: Option<Waiting>,
    time: Option<String>,
    reference: &SessionReference,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut line = row()
        .key(detail_key(reference))
        .w_full()
        .min_w(0.0)
        .pl(20.0)
        .gap(5.0)
        .center_y();
    // The Provider is drawn and named as the catalog of the Server the Session lives on says, a paired Remote's ACP
    // Provider by the plug like a local one.
    if let Some(provider) = provider
        && let Some(glyph) = picker.glyph_on(&reference.origin, provider)
    {
        line = line.child(icons::glyph(glyph, 11.0, c.text_faint));
    }
    let mut parts = Vec::new();
    if let Some(provider) = provider {
        parts.push(
            picker
                .display_name_on(&reference.origin, provider)
                .to_owned(),
        );
    }
    if let Some(model) = model {
        parts.push(model_named(model).to_owned());
    }
    line = line.child(
        text(parts.join(" · "))
            .font(kit.ty.small)
            .color(c.text_faint)
            .truncate()
            .grow(1.0)
            .min_w(0.0),
    );
    if let Some((word, role)) = status.and_then(outcome_word) {
        line = line.child(text(word).font(kit.ty.small).color(theme::role(kit, role)));
    }
    if let Some(slot) = right_slot(waiting, time, reference, kit) {
        line = line.child(slot);
    }
    line
}

/// Wraps one entry's content with depth indentation, open-Session fill,
/// keyboard focus border, optional click-to-open, and optional secondary-press
/// Stop menu.
#[allow(clippy::too_many_arguments)]
fn selectable_row(
    key: String,
    label: String,
    depth: usize,
    is_open: bool,
    is_focused: bool,
    can_open: bool,
    open_target: Option<SessionReference>,
    stop_target: Option<(SessionReference, bool)>,
    content: El,
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let mut inner = row()
        .w_full()
        .min_w(0.0)
        .pl(8.0 + depth as f32 * 16.0)
        .pr(8.0)
        .py(5.0)
        .radius(kit.radius.sm)
        .child(content);
    if is_open {
        inner = inner.fill(c.layer_03);
    }
    if is_focused {
        inner = inner.border(1.0, c.border_focus);
    }

    let mut main_el = if let Some(target) = open_target
        && can_open
    {
        kit.interactive(inner)
            .key(key)
            .role("button")
            .label(label)
            .focus_selected(is_open || is_focused)
            .preserve_focus_on_press(true)
            .on_press(move |window: &mut Window, tx: &mut Tx| {
                window.open_tree_entry(target.clone());
                window.focus_main_foot(tx);
            })
    } else {
        inner.key(key).role("listitem").label(label).opacity(0.7)
    };

    if let Some((stop_ref, disabled)) = stop_target {
        main_el = main_el.on_secondary_press(
            move |_window: &mut Window, press: PointerPress, tx: &mut Tx| {
                let stop_ref = stop_ref.clone();
                let menu = PopupMenu::new()
                    .item(PopupItem::new(STOP_SUBAGENT.0, STOP_SUBAGENT.1).enabled(!disabled));
                tx.popup_menu(menu, press, move |window: &mut Window, picked, _tx| {
                    if !disabled && picked == Some(STOP_SUBAGENT.0) {
                        window.stop_subagent(stop_ref.clone());
                    }
                });
            },
        );
    }

    main_el
}

fn right_slot(
    waiting: Option<Waiting>,
    time: Option<String>,
    reference: &SessionReference,
    kit: &Kit,
) -> Option<El> {
    if let Some(waiting) = waiting {
        return Some(
            text(waiting.words())
                .key(intervention_key(reference))
                .font(kit.ty.small)
                .color(theme::role(kit, StatusRole::Warning)),
        );
    }
    time.map(|said| text(said).font(kit.ty.small).color(kit.c.text_faint))
}

fn outcome_word(status: ActivityStatus) -> Option<(&'static str, StatusRole)> {
    match status {
        ActivityStatus::Failed => Some(("Failed", StatusRole::Error)),
        ActivityStatus::Interrupted => Some(("Stopped", StatusRole::Warning)),
        ActivityStatus::Active | ActivityStatus::Completed | ActivityStatus::Unknown => None,
    }
}

fn work_time(
    working: bool,
    worked_ms: Option<u64>,
    working_since: Option<SessionTimestamp>,
    monitoring: bool,
    now: SessionTimestamp,
) -> Option<String> {
    if working {
        working_since.map(|since| {
            let earlier = worked_ms.unwrap_or(0);
            working_duration(SessionTimestamp(since.0.saturating_sub(earlier)), now.0)
        })
    } else if monitoring {
        Some(MONITORING.to_owned())
    } else {
        worked_ms.map(humanized_duration)
    }
}

/// What a screen reader is told of an entry: its Title, where it works where its entry names that, then why it cannot
/// be reached where it cannot, or else what waits in it.
fn entry_spoken(
    title: &str,
    place: Option<&str>,
    waiting: Option<Waiting>,
    silent: Option<&str>,
) -> String {
    let mut spoken = Vec::new();
    if !title.is_empty() && Some(title) != silent {
        spoken.push(title);
    }
    spoken.extend(place);
    match (silent, waiting) {
        (Some(silent), _) => spoken.push(silent),
        (None, Some(waiting)) => spoken.push(waiting.words()),
        (None, None) => {}
    }
    spoken.join(", ")
}

/// Key handler for the Aside as one unified list across its Sections:
/// - List keys (`↑`/`↓`, plus `⌃N`/`⌃P` on a Mac alone) walk all entries.
/// - `Return` opens the focused entry.
/// - `X` stops the focused entry immediately if working and stoppable.
/// - `Esc` returns focus to the composer (or Subagent bar).
fn handle_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if window.overlay_open() || window.model.key_surface() != KeySurface::Aside {
        return false;
    }
    let entries = unified_entries(window);
    let keys: Vec<AsideItemKey> = entries.iter().map(AsideEntry::key).collect();
    let current = window
        .model
        .open()
        .route()
        .cloned()
        .map(AsideItemKey::Session);

    if let Some(step) = list_step(window.platform, ev) {
        window.model.close_subagent_picker();
        window.aside_focused = true;
        window.composer.focused = false;
        window
            .model
            .aside_focus_mut()
            .move_selection(&keys, step.delta(), current.as_ref());
        if let Some(index) = window.model.aside_focus_mut().resolve(&keys)
            && let Some(entry) = entries.get(index)
        {
            let (scroll_key, row_key) = entry.scroll_target();
            tx.scroll_into_view_in(scroll_key, row_key);
        }
        return true;
    }
    if bare(ev.mods) && ev.key == Key::Enter {
        if window.model.aside_focus().focused().is_none() {
            window.model.aside_focus_mut().seed(&keys, current.as_ref());
        }
        if let Some(index) = window.model.aside_focus_mut().resolve(&keys)
            && let Some(entry) = entries.get(index)
        {
            match entry {
                AsideEntry::Session {
                    reference,
                    can_open: true,
                    ..
                } => {
                    window.open_tree_entry(reference.clone());
                    window.focus_main_foot(tx);
                }
                AsideEntry::ChangedFile {
                    path,
                    can_open: true,
                } => {
                    window.open_file_diff_sheet(path.clone());
                }
                AsideEntry::Session {
                    can_open: false, ..
                }
                | AsideEntry::ChangedFile {
                    can_open: false, ..
                } => {
                    window.aside_focused = true;
                    window.composer.focused = false;
                }
            }
        }
        return true;
    }
    if is_stop_key(ev) {
        if window.model.aside_focus().focused().is_none() {
            window.model.aside_focus_mut().seed(&keys, current.as_ref());
        }
        window.aside_focused = true;
        window.composer.focused = false;
        if let Some(index) = window.model.aside_focus_mut().resolve(&keys)
            && let Some(AsideEntry::Session {
                reference,
                can_stop: true,
                ..
            }) = entries.get(index)
        {
            window.stop_subagent(reference.clone());
        }
        return true;
    }
    false
}

/// Polled on every frame: keeps `aside_focused` in sync when focus leaves the
/// Aside or the Aside shuts, and wakes the window on `Timings::live_work_tick`
/// while the Aside shows any working entry ticking its duration.
pub(crate) fn poll(window: &mut Window, clock: f64, tx: &mut Tx) -> bool {
    let attached = matches!(window.server, ServerStanding::Attached);
    let mut changed = false;
    if window.aside_focused {
        let aside_closed = !window.panes.aside.is_open();
        let lost_focus = !attached
            || aside_closed
            || window.composer.focused
            || window.sidebar.search.focused
            || window.reconnect_overlay_open()
            || window.restart_dialog_open()
            || window.model.diff_sheet().is_some()
            || window.has_picker_open()
            || window.model.subagent_picker().is_open();
        if lost_focus {
            window.leave_aside();
            if aside_closed
                && attached
                && !window.reconnect_overlay_open()
                && !window.restart_dialog_open()
                && window.model.diff_sheet().is_none()
                && !window.has_picker_open()
                && window.model.open_approval().is_none()
                && !window.model.subagent_picker().is_open()
                && !window.sidebar.search.focused
                && !window.sidebar.choosing_scope
                && window.sidebar.menu.is_none()
                && window.sidebar.unreachable_menu.is_none()
            {
                window.focus_main_foot(tx);
            }
            changed = true;
        }
    }
    if attached {
        let open_route = window.model.open().route().cloned();
        if open_route != window.aside_state.changes.session {
            window.aside_state.changes.switch_session(open_route);
        }
        if window.model.open().opening_error().is_some()
            || window.model.open().waiting_for_remote().is_some()
        {
            window.aside_state.changes.held = None;
        } else if let ChangesReading::Ready(entries) = window.model.changed_files()
            && window.model.open().snapshot().is_some()
        {
            window.aside_state.changes.record_live(entries);
        }
        changed |= context::poll_cache_tick(window, tx);
    }
    if !attached || !window.aside_state.shows_live_work.get() {
        window.aside_state.ticked_at = None;
        return changed;
    }
    let tick = window.timings.live_work_tick.as_secs_f64();
    let since = *window.aside_state.ticked_at.get_or_insert(clock);
    let waited = clock - since;
    let ticks = waited >= tick;
    if ticks {
        window.aside_state.ticked_at = Some(clock);
    }
    let left = if ticks { tick } else { tick - waited };
    tx.wake_after(Duration::from_secs_f64(left));
    changed || ticks
}

impl Window {
    /// Clears Aside keyboard focus and unified list row selection.
    pub(crate) fn leave_aside(&mut self) {
        self.aside_focused = false;
        self.model.aside_focus_mut().clear();
        if self.model.focused_surface() == FocusedSurface::Aside {
            self.set_model_focus(FocusedSurface::Main);
        }
    }

    /// Gives the keys to the Aside, closing any open Subagent Picker and
    /// seeding row focus on the open Session's entry (or the first entry
    /// across its Sections).
    pub(crate) fn focus_aside(&mut self, tx: &mut Tx) {
        self.model.close_subagent_picker();
        let entries = unified_entries(self);
        let keys: Vec<AsideItemKey> = entries.iter().map(AsideEntry::key).collect();
        let current = self
            .model
            .open()
            .route()
            .cloned()
            .map(AsideItemKey::Session);
        self.model.aside_focus_mut().seed(&keys, current.as_ref());
        self.set_model_focus(FocusedSurface::Aside);
        self.aside_focused = true;
        self.composer.focused = false;
        self.sidebar.search.focused = false;
        self.synced_surface = Some(self.model.key_surface());
        tx.focus_when_shown("aside", false);
    }
}

#[cfg(test)]
mod context_tests;
#[cfg(test)]
mod tests;
