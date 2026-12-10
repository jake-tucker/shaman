//! The inbox, in the Sidebar's place: the way back to the Sessions and what reads or files an issue; the search; what
//! view, Servers and filters it shows; and a row for each issue, however many Servers list it.

use rune::{Cursor, El, Key, KeyEvent, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Kit, Menu, MenuItem, SegmentedControl, Spinner,
    TextInput,
};
use shaman_client_model::issues::{
    FilterChoice, InboxRow, InboxStanding, Involvement, IssueAt, IssuesFocus, OriginScope,
    TextField, plain,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{IssueListSort, IssueListState, Outlook};

use super::{IssuesAct, does, parts, popovers};
use crate::chords::list_step;
use crate::composer::bare;
use crate::theme::{self, Styles};
use crate::window::Window;

pub(crate) const INBOX_KEY: &str = "issues-inbox";
pub(crate) const BACK_KEY: &str = "issues-back";
pub(crate) const REFRESH_KEY: &str = "issues-refresh";
pub(crate) const NEW_KEY: &str = "issues-new";
pub(crate) const SEARCH_KEY: &str = "issues-search";
pub(crate) const VIEWS_KEY: &str = "issues-views";
/// The mark of a view whose filters were changed since it was turned to.
pub(crate) const EDITED_KEY: &str = "issues-view-edited";
pub(crate) const ORIGINS_KEY: &str = "issues-origins";
pub(crate) const FILTERS_KEY: &str = "issues-filters";
pub(crate) const FILTERS_PANEL_KEY: &str = "issues-filters-panel";
pub(crate) const STATE_FILTER_KEY: &str = "issues-filter-state";
pub(crate) const INVOLVEMENT_KEY: &str = "issues-filter-involvement";
pub(crate) const SORT_KEY: &str = "issues-filter-sort";
pub(crate) const LABELS_KEY: &str = "issues-filter-labels";
pub(crate) const ASSIGNEE_KEY: &str = "issues-filter-assignee";
pub(crate) const RESET_KEY: &str = "issues-filter-reset";
pub(crate) const LIST_KEY: &str = "issues-list";
pub(crate) const ROWS_KEY: &str = "issues-rows";
pub(crate) const EMPTY_KEY: &str = "issues-empty";
pub(crate) const MORE_KEY: &str = "issues-more";

/// The way back to the Sessions, here and in the band.
pub(crate) const SESSIONS: &str = "← Sessions";

/// The widest the Server read is named in the inbox's head, in points.
const ORIGIN_WIDTH: f32 = 112.0;

/// How many of a row's labels its dots stand for.
const DOTS: usize = 5;

const INVOLVEMENTS: [Involvement; 4] = [
    Involvement::Everyone,
    Involvement::AssignedToMe,
    Involvement::CreatedByMe,
    Involvement::MentioningMe,
];

/// Element key of an issue's row.
pub(crate) fn row_key(at: &IssueAt) -> String {
    format!(
        "issue-row-{}-{}-{}-{}",
        at.origin.remote_name().unwrap_or("local"),
        at.issue.host,
        at.issue.scope,
        at.issue.key
    )
}

/// Element key of a Workspace's box among the filters.
pub(crate) fn workspace_key(place: usize) -> String {
    format!("issues-filter-workspace-{place}")
}

/// Element key of a Server in the menu of those read.
pub(crate) fn origin_key(scope: &OriginScope) -> String {
    match scope {
        OriginScope::Everywhere => "issues-origin-everywhere".to_owned(),
        OriginScope::One(Outlook::Local) => "issues-origin-local".to_owned(),
        OriginScope::One(Outlook::Remote(name)) => format!("issues-origin-remote-{name}"),
    }
}

/// The inbox, what stands over it pushed into `layer`.
pub(crate) fn view(window: &Window, styles: &Styles, layer: &mut Vec<El>) -> El {
    let kit = &styles.kit;
    let mut list = col()
        .key(LIST_KEY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default());
    if window.issues.filters_open {
        list = list.child(filters(window, kit));
    }
    list = list.child(rows(window, kit));
    col()
        .key(INBOX_KEY)
        .w_full()
        .h_full()
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.issues_part_entered(IssuesFocus::Inbox);
            }
        })
        .child(head(window, kit, layer))
        .child(list)
        .child(crate::sessions::foot(window, kit))
}

fn head(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let browser = window.browsed();
    let mut search = TextInput::new(&window.issues.fields.search)
        .label("Search issues")
        .placeholder("Search issues…")
        .width(None)
        .leading_icon(kit.glyph.search)
        .active_descendant(browser.selected().map(|at| row_key(&at)))
        .on_edit(|window: &mut Window| &mut window.issues.fields.search)
        .on_change(|window: &mut Window, _| window.issue_field_edited(TextField::Search))
        .on_key(search_key);
    if !window.issues.fields.search.text.is_empty() {
        search = search.clear_button().clear_button_label("Clear the search");
    }
    let search = search.build(kit).key(SEARCH_KEY);
    col()
        .w_full()
        .px(10.0)
        .pb(8.0)
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(2.0)
                .center_y()
                .child(parts::act(
                    SESSIONS,
                    ButtonVariant::Ghost,
                    BACK_KEY,
                    IssuesAct::Close,
                    kit,
                ))
                .child(row().grow(1.0))
                .child(parts::icon_act(
                    &parts::REFRESH_ICON,
                    "Refresh issues",
                    REFRESH_KEY,
                    IssuesAct::Refresh,
                    kit,
                ))
                .child(parts::icon_act(
                    &rune_kit::glyphs::PLUS,
                    "New issue",
                    NEW_KEY,
                    IssuesAct::NewIssue,
                    kit,
                )),
        )
        .child(search)
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(4.0)
                .center_y()
                // A view's name may be as long as its reader likes, and gives way to the rest.
                .child(views(window, kit, layer).shrink().min_w(0.0))
                .child(row().child(origins(window, kit, layer)))
                .child(row().child(filters_trigger(window, kit))),
        )
}

/// The search's keys: the list's move the selection while it is typed, and Return searches for it.
fn search_key(window: &mut Window, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(step) = list_step(window.platform, ev) {
        window.run_issues(IssuesAct::Step(step), tx);
        return true;
    }
    if ev.key == Key::Enter && bare(ev.mods) {
        window.run_issues(IssuesAct::Search, tx);
        return true;
    }
    false
}

/// A control of the inbox's head opening something: `words`, cut to the room there is, and a chevron.
fn trigger(
    words: String,
    mark: Option<El>,
    label: String,
    key: &'static str,
    open: bool,
    act: IssuesAct,
    kit: &Kit,
) -> El {
    kit.interactive(
        row()
            .key(key)
            .h(26.0)
            .px(7.0)
            .gap(3.0)
            .min_w(0.0)
            .shrink()
            .center_y()
            .radius(kit.radius.md)
            .border(1.0, kit.c.border_base)
            .child(
                text(words)
                    .key(format!("{key}-words"))
                    .font(kit.ty.small)
                    .color(kit.c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
            .children(mark)
            .child(icon(kit.glyph.chevron_down, 12.0).color(kit.c.icon_muted)),
    )
    .role("button")
    .focusable(true)
    .label(label)
    .expanded(open)
    .on_press(does(act))
}

fn views(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let (name, changed) = window.browsed().view_label();
    let label = if changed {
        format!("View: {name}, edited")
    } else {
        format!("View: {name}")
    };
    popovers::views(
        window,
        trigger(
            name,
            // A mark the name never crowds out: its filters were changed since it was turned to.
            changed.then(|| parts::dot(6.0, theme::role(kit, StatusRole::Info)).key(EDITED_KEY)),
            label,
            VIEWS_KEY,
            popovers::views_open(window),
            IssuesAct::OpenViews,
            kit,
        ),
        kit,
        layer,
    )
}

fn origins(window: &Window, kit: &Kit, layer: &mut Vec<El>) -> El {
    let browser = window.browsed();
    let scope = browser.scope();
    let label = plain::one_line(&scope.label());
    let mut menu = Menu::new("issues-origins-menu")
        .label("Show issues from")
        .trigger(
            trigger(
                label.clone(),
                None,
                format!("Issues from: {label}"),
                ORIGINS_KEY,
                window.issues.origins_open,
                IssuesAct::Origins,
                kit,
            )
            .max_w(ORIGIN_WIDTH),
        )
        .open(window.issues.origins_open)
        .min_width(180.0)
        .on_close_tx(|window: &mut Window, _| window.issues.origins_open = false);
    for offered in std::iter::once(OriginScope::Everywhere)
        .chain(browser.origins().iter().cloned().map(OriginScope::One))
    {
        let chosen = offered == *scope;
        menu = menu.item(
            MenuItem::new(plain::one_line(&offered.label()))
                .key(origin_key(&offered))
                .checked(chosen)
                .on_select_tx(does(IssuesAct::Origin(offered))),
        );
    }
    menu.build(kit, layer)
}

fn filters_trigger(window: &Window, kit: &Kit) -> El {
    let (words, label) = match window.browsed().filter().active() {
        0 => ("Filters".to_owned(), "Filters".to_owned()),
        active => (
            format!("Filters · {active}"),
            format!("Filters, {active} on"),
        ),
    };
    trigger(
        words,
        None,
        label,
        FILTERS_KEY,
        window.issues.filters_open,
        IssuesAct::Filters,
        kit,
    )
}

/// The filters, over the rows they narrow: each shows every value it takes, and what is chosen shows at once.
fn filters(window: &Window, kit: &Kit) -> El {
    let browser = window.browsed();
    let filter = browser.filter();
    let heading = |words: &'static str| {
        text(words)
            .font(kit.ty.small_medium)
            .color(kit.c.text_muted)
            .a11y_hidden()
    };
    let states = [
        IssueListState::Open,
        IssueListState::Closed,
        IssueListState::All,
    ];
    let sorts = [IssueListSort::Updated, IssueListSort::Created];
    let mut involvement = col()
        .key(INVOLVEMENT_KEY)
        .role("radiogroup")
        .label("Involvement")
        .w_full()
        .gap(1.0);
    for (place, offered) in INVOLVEMENTS.into_iter().enumerate() {
        let chosen = filter.involvement() == offered;
        involvement = involvement.child(
            kit.interactive(
                row()
                    .key(format!("{INVOLVEMENT_KEY}-{place}"))
                    .w_full()
                    .h(24.0)
                    .px(6.0)
                    .gap(7.0)
                    .center_y()
                    .radius(kit.radius.sm)
                    .child(
                        icon(kit.glyph.check_small, 12.0)
                            .color(kit.c.icon_base)
                            .opacity(if chosen { 1.0 } else { 0.0 })
                            .a11y_hidden(),
                    )
                    .child(
                        text(offered.label())
                            .font(kit.ty.small)
                            .color(kit.c.text_base),
                    ),
            )
            .role("radio")
            .focusable(true)
            .checked(chosen)
            .label(offered.label())
            .on_press(does(IssuesAct::Filter(FilterChoice::Involvement(offered)))),
        );
    }
    let typed = |edit, label: &'static str, placeholder: &'static str, assignee: bool| {
        TextInput::new(edit)
            .label(label)
            .placeholder(placeholder)
            .width(None)
            .on_submit(move |window: &mut Window, _: &mut Tx| window.issue_filter_typed(assignee))
            .on_blur(move |window: &mut Window, _: &mut Tx| window.issue_filter_typed(assignee))
    };
    let mut panel = col()
        .key(FILTERS_PANEL_KEY)
        .role("group")
        .label("Filters")
        .focusable(true)
        .w_full()
        .px(12.0)
        .py(10.0)
        .gap(7.0)
        .fill(kit.c.bg_base)
        .border_sides([1.0, 0.0, 1.0, 0.0], kit.c.border_muted)
        .child(heading("State"))
        .child(
            SegmentedControl::new(
                &["Open", "Closed", "All"],
                states.iter().position(|state| *state == filter.wire.state),
            )
            .label("State")
            .width(None)
            .on_pick(move |window: &mut Window, place, tx: &mut Tx| {
                window.run_issues(IssuesAct::Filter(FilterChoice::State(states[place])), tx);
            })
            .build(kit)
            .key(STATE_FILTER_KEY),
        )
        .child(heading("Involvement"))
        .child(involvement)
        .child(heading("Labels"))
        .child(
            typed(
                &window.issues.fields.labels,
                "Labels, parted by commas",
                "bug, help wanted",
                false,
            )
            .on_edit(|window: &mut Window| &mut window.issues.fields.labels)
            .build(kit)
            .key(LABELS_KEY),
        )
        .child(heading("Assignee"))
        .child(
            typed(
                &window.issues.fields.assignee,
                "Assignee's login",
                "Anyone",
                true,
            )
            .on_edit(|window: &mut Window| &mut window.issues.fields.assignee)
            .build(kit)
            .key(ASSIGNEE_KEY),
        )
        .child(heading("Sort"))
        .child(
            SegmentedControl::new(
                &["Recently updated", "Newest"],
                sorts.iter().position(|sort| *sort == filter.wire.sort),
            )
            .label("Sort")
            .width(None)
            .on_pick(move |window: &mut Window, place, tx: &mut Tx| {
                window.run_issues(IssuesAct::Filter(FilterChoice::Sort(sorts[place])), tx);
            })
            .build(kit)
            .key(SORT_KEY),
        );
    let workspaces = browser.workspace_filters();
    if !workspaces.is_empty() {
        panel = panel.child(heading("Workspaces"));
    }
    for (place, workspace) in workspaces.into_iter().enumerate() {
        let act = IssuesAct::Filter(FilterChoice::Workspace {
            origin: workspace.origin,
            id: workspace.id,
            shown: !workspace.shown,
        });
        panel = panel.child(
            Checkbox::new(workspace.shown)
                .label(plain::one_line(&workspace.label))
                .on_toggle_tx(does(act))
                .build(kit)
                .key(workspace_key(place)),
        );
    }
    if filter.active() > 0 {
        panel = panel.child(parts::act(
            "Clear filters",
            ButtonVariant::Outline,
            RESET_KEY,
            IssuesAct::ResetFilters,
            kit,
        ));
    }
    panel
}

/// The rows, or what stands in their place.
fn rows(window: &Window, kit: &Kit) -> El {
    let browser = window.browsed();
    let mut list = col().w_full().px(6.0).py(6.0).gap(1.0);
    match browser.standing() {
        InboxStanding::Rows => {}
        InboxStanding::Reading => {
            return list.child(
                row()
                    .key(EMPTY_KEY)
                    .role("status")
                    .gap(8.0)
                    .padding(8.0)
                    .center_y()
                    .child(Spinner::new().size(12.0).color(kit.c.icon_muted).build(kit))
                    .child(parts::quiet("Reading issues…", kit)),
            );
        }
        InboxStanding::Empty(words) => {
            return list.child(parts::quiet(words, kit).key(EMPTY_KEY).wrap().padding(8.0));
        }
        // The reader says why.
        InboxStanding::Blocked => {
            return list.child(
                parts::quiet("No issues could be read", kit)
                    .key(EMPTY_KEY)
                    .wrap()
                    .padding(8.0),
            );
        }
    }
    let issues = browser.rows();
    let total = issues.len();
    let mut rows = col()
        .key(ROWS_KEY)
        .role("listbox")
        .label("Issues")
        .focus_group()
        .w_full()
        .gap(1.0)
        .on_key(|window: &mut Window, ev: &KeyEvent, tx: &mut Tx| {
            let Some(step) = list_step(window.platform, ev) else {
                return false;
            };
            window.run_issues(IssuesAct::Step(step), tx);
            true
        });
    for (place, issue) in issues.iter().enumerate() {
        rows = rows.child(issue_row(window, issue, (place + 1, total), kit));
    }
    list = list.child(rows);
    if browser.offers_more() {
        let reading = browser.is_reading_more();
        list = list.child(
            Button::new(if reading {
                "Reading more…"
            } else {
                "Load more"
            })
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .disabled(reading)
            .on_press(does(IssuesAct::LoadMore))
            .build(kit)
            .key(MORE_KEY)
            .w_full(),
        );
    }
    list
}

/// One issue: how it stands, its key and place and how long ago it changed, over its title; then, where there is any,
/// what Remote it is reached through, that it may only be read, and its labels' dots.
fn issue_row(
    window: &Window,
    issue: &InboxRow,
    (position, total): (usize, usize),
    kit: &Kit,
) -> El {
    let c = &kit.c;
    let summary = &issue.summary;
    let age = parts::age(summary.updated_at, window.browsed().now());
    let place = plain::one_line(&issue.place);
    let state = parts::state_words(&summary.state);
    let mut said = vec![state, place.clone()];
    // On the fill that marks the one selected, quieter words would not read.
    let quiet = |words: String| {
        text(words).font(kit.ty.small).color(if issue.selected {
            c.text_base
        } else {
            c.text_muted
        })
    };
    let mut marks = row().gap(6.0).center_y().min_w(0.0);
    let mut marked = false;
    if let Some(remote) = issue.at.origin.remote_name() {
        let remote = plain::one_line(remote);
        said.push(format!("on {remote}"));
        marks = marks.child(quiet(remote).truncate().min_w(0.0));
        marked = true;
    }
    if !summary.writable {
        said.push("read-only".to_owned());
        marks = marks.child(
            row()
                .gap(3.0)
                .center_y()
                .child(icon(kit.glyph.lock, 11.0).color(c.icon_muted))
                .child(quiet(parts::READ_ONLY.to_owned())),
        );
        marked = true;
    }
    if !summary.labels.is_empty() {
        said.push(
            summary
                .labels
                .iter()
                .map(|label| plain::one_line(&label.name))
                .collect::<Vec<_>>()
                .join(", "),
        );
        let mut dots = row().gap(3.0).center_y();
        for label in summary.labels.iter().take(DOTS) {
            dots = dots.child(parts::label_dot(label.color.as_deref(), kit));
        }
        marks = marks.child(dots);
        marked = true;
    }
    said.push(format!("updated {age} ago"));
    let item = col()
        .key(row_key(&issue.at))
        .role("option")
        .label(format!("{} {}", summary.display_key, summary.title))
        .description(said.join(" · "))
        .position_in_set(position, total)
        .focusable(true)
        .focus_selected(issue.selected)
        .w_full()
        .min_w(0.0)
        .px(8.0)
        .py(6.0)
        .gap(2.0)
        .radius(kit.radius.md)
        .cursor(Cursor::Pointer)
        .on_press(does(IssuesAct::Select(issue.at.clone())))
        .child(
            row()
                .w_full()
                .min_w(0.0)
                .gap(6.0)
                .center_y()
                .child(parts::dot(
                    7.0,
                    parts::state_color(summary.state.category, kit),
                ))
                .child(
                    quiet(format!("{} · {place}", summary.display_key))
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(quiet(age)),
        )
        .child(
            text(summary.title.clone())
                .key(format!("{}-title", row_key(&issue.at)))
                .font(if issue.selected {
                    kit.ty.ui_medium
                } else {
                    kit.ty.ui
                })
                .color(c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .children(marked.then_some(marks));
    if issue.selected {
        item.fill(c.layer_03)
    } else {
        kit.interactive(item)
    }
}
