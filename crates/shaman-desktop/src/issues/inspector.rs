//! The inspector, in the Aside's place: what may be done with the issue shown, how it stands, and what it is linked to.
//! What may not be changed shows what it holds and offers nothing.

use rune::{El, ScrollSpec, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use shaman_client_model::issues::{
    InspectorItem, IssueChange, IssuesFocus, LINK_TO_SESSION, LinkedSessionReading, PickerKind,
    START_A_SESSION, THIS_MACHINE, plain,
};
use shaman_client_model::status::StatusRole;
use shaman_protocol::{IssueLinkSource, IssueLinkedPullRequest, PullRequestState};

use super::{IssuesAct, does, parts, popovers};
use crate::controls::sentence_case;
use crate::theme::{self, Styles};
use crate::window::Window;

pub(crate) const INSPECTOR_KEY: &str = "issues-inspector";

/// Element key of an item.
pub(crate) fn item_key(item: &InspectorItem) -> String {
    match item {
        InspectorItem::Start => "issue-inspect-start".to_owned(),
        InspectorItem::Link => "issue-inspect-link".to_owned(),
        InspectorItem::State => "issue-inspect-state".to_owned(),
        InspectorItem::Labels => "issue-inspect-labels".to_owned(),
        InspectorItem::Assignees => "issue-inspect-assignees".to_owned(),
        InspectorItem::PullRequest(url) => format!("issue-inspect-pr-{url}"),
        InspectorItem::Session(session) => format!(
            "issue-inspect-session-{}-{}",
            session.origin.remote_name().unwrap_or("local"),
            session.session_id
        ),
        InspectorItem::Open => "issue-inspect-open".to_owned(),
    }
}

/// Element key of what takes the issue's link from a Session.
pub(crate) fn unlink_key(linked: &LinkedSessionReading) -> String {
    format!(
        "{}-unlink",
        item_key(&InspectorItem::Session(linked.session.clone()))
    )
}

/// The inspector, what stands over it pushed into `layer`.
pub(crate) fn view(window: &Window, styles: &Styles, layer: &mut Vec<El>) -> El {
    let kit = &styles.kit;
    let browser = window.browsed();
    let panel = col()
        .key(INSPECTOR_KEY)
        .role("complementary")
        .label("About this issue")
        .w_full()
        .h_full()
        .min_h(0.0)
        .on_focus_within_change(|window: &mut Window, within: bool, _| {
            if within {
                window.issues_part_entered(IssuesFocus::Inspector);
            }
        })
        .scroll(ScrollSpec::default());
    let Some(reading) = browser.reading() else {
        return panel;
    };
    let mut page = col().w_full().min_w(0.0).px(14.0).py(14.0).gap(16.0).child(
        col()
            .w_full()
            .gap(6.0)
            .child(
                Button::new(START_A_SESSION)
                    .variant(ButtonVariant::Contrast)
                    .on_press(does(IssuesAct::Inspect(InspectorItem::Start)))
                    .build(kit)
                    .key(item_key(&InspectorItem::Start))
                    .w_full(),
            )
            .child(popovers::link(
                window,
                Button::new(LINK_TO_SESSION)
                    .variant(ButtonVariant::Outline)
                    .on_press(does(IssuesAct::Inspect(InspectorItem::Link)))
                    .build(kit)
                    .key(item_key(&InspectorItem::Link))
                    .w_full(),
                kit,
                layer,
            )),
    );
    if let Some(summary) = reading.summary {
        let state = change(
            browser.withheld(&IssueChange::State),
            InspectorItem::State,
            kit,
        );
        let labels = change(
            browser.withheld(&IssueChange::Labels),
            InspectorItem::Labels,
            kit,
        );
        let assignees = change(
            browser.withheld(&IssueChange::Assignees),
            InspectorItem::Assignees,
            kit,
        );
        page = page.child(section(
            "State",
            state.map(|trigger| popovers::state(window, trigger, kit, layer)),
            held(
                vec![parts::state_pill(&summary.state, kit).key("issue-inspect-state-now")],
                kit,
            ),
            kit,
        ));
        page = page.child(section(
            "Labels",
            labels.map(|trigger| {
                popovers::choices(window, PickerKind::Labels, false, trigger, kit, layer)
            }),
            held(
                summary
                    .labels
                    .iter()
                    .map(|label| parts::label_pill(label, kit))
                    .collect(),
                kit,
            ),
            kit,
        ));
        page = page.child(section(
            "Assignees",
            assignees.map(|trigger| {
                popovers::choices(window, PickerKind::Assignees, false, trigger, kit, layer)
            }),
            held(
                summary
                    .assignees
                    .iter()
                    .map(|person| parts::pill(None, parts::login(Some(person)), kit))
                    .collect(),
                kit,
            ),
            kit,
        ));
    }
    let named = browser.pull_requests();
    if !named.is_empty() {
        page = page.child(section(
            "Linked pull requests",
            None,
            col()
                .w_full()
                .gap(6.0)
                .children(named.into_iter().map(|named| {
                    let checks = window.model.linked_checks(&reading.at.origin, named);
                    pull_request(named, checks, kit)
                })),
            kit,
        ));
    }
    let linked = browser.linked_sessions();
    if !linked.is_empty() {
        page = page.child(section(
            "Linked sessions",
            None,
            col()
                .w_full()
                .gap(6.0)
                .children(linked.iter().map(|linked| session(linked, kit))),
            kit,
        ));
    }
    let origin = reading
        .at
        .origin
        .remote_name()
        .map_or_else(|| THIS_MACHINE.to_owned(), plain::one_line);
    page = page.child(section(
        "Repository",
        None,
        col()
            .key("issue-inspect-scope")
            .w_full()
            .min_w(0.0)
            .gap(2.0)
            .child(
                text(plain::one_line(&reading.at.issue.scope))
                    .font(kit.ty.ui)
                    .color(kit.c.text_base)
                    .truncate()
                    .min_w(0.0),
            )
            .child(
                parts::quiet(
                    format!("{} · {origin}", plain::one_line(&reading.at.issue.host)),
                    kit,
                )
                .truncate()
                .min_w(0.0),
            ),
        kit,
    ));
    panel.child(page)
}

/// What opens the picker changing `item`, where nothing withholds it.
fn change(withheld: Option<String>, item: InspectorItem, kit: &Kit) -> Option<El> {
    let label = match item {
        InspectorItem::State => "Change state",
        InspectorItem::Labels => "Change labels",
        _ => "Change assignees",
    };
    withheld.is_none().then(|| {
        Button::new("Change")
            .variant(ButtonVariant::Ghost)
            .control_size(ControlSize::Small)
            .on_press(does(IssuesAct::Inspect(item.clone())))
            .build(kit)
            .key(item_key(&item))
            .label(label)
    })
}

fn section(title: &'static str, act: Option<El>, held: El, kit: &Kit) -> El {
    col()
        .key(format!("issue-section-{title}"))
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(
            row()
                .w_full()
                .h(24.0)
                .center_y()
                .child(
                    text(title)
                        .role("heading")
                        .level(2)
                        .font(kit.ty.small_medium)
                        .color(kit.c.text_muted),
                )
                .child(row().grow(1.0))
                .children(act),
        )
        .child(held)
}

/// What a set holds, or that it holds nothing.
fn held(pills: Vec<El>, kit: &Kit) -> El {
    if pills.is_empty() {
        return parts::quiet("None", kit);
    }
    row()
        .w_full()
        .min_w(0.0)
        .gap(5.0)
        .wrap()
        .children(pills.into_iter().map(|pill| pill.max_w(240.0)))
}

/// A pull request the issue names, and whether merging it closes the issue.
fn pull_request(
    named: &IssueLinkedPullRequest,
    checks: Option<(&'static str, StatusRole)>,
    kit: &Kit,
) -> El {
    let (mark, state) = match named.state {
        PullRequestState::Open => (theme::role(kit, StatusRole::Success), "open"),
        PullRequestState::Merged => (theme::role(kit, StatusRole::Info), "merged"),
        PullRequestState::Closed => (theme::role(kit, StatusRole::Error), "closed"),
        PullRequestState::Unknown => (kit.c.icon_muted, "in a state this app doesn't know"),
    };
    let tie = if named.closes_issue {
        "Closes this issue"
    } else {
        "Mentions this issue"
    };
    let stands = format!("{tie} · {state}");
    let mut about = stands.clone();
    if let Some((checks, _)) = checks {
        about.push_str(&format!(" · {checks}"));
    }
    let item = InspectorItem::PullRequest(named.url.clone());
    let card = card(&item, kit).child(parts::dot(7.0, mark).mt(5.0)).child(
        words(
            format!("{} {}", named.display_key, named.title),
            stands,
            kit,
        )
        // On a line of their own, so a narrow Aside never cuts them short.
        .children(checks.map(|(checks, role)| {
            row()
                .w_full()
                .min_w(0.0)
                .gap(5.0)
                .center_y()
                .child(parts::dot(6.0, theme::role(kit, role)))
                .child(parts::quiet(sentence_case(checks), kit))
        })),
    );
    if named.url.is_empty() {
        return card;
    }
    kit.interactive(card)
        .role("link")
        .focusable(true)
        .label(format!("{} {}", named.display_key, named.title))
        .description(about)
        .on_press(does(IssuesAct::Inspect(item)))
}

/// A Session linking the issue: pressed, it is turned to; its `×` takes the link away.
fn session(linked: &LinkedSessionReading, kit: &Kit) -> El {
    let item = InspectorItem::Session(linked.session.clone());
    let title = if linked.title.is_empty() {
        "Untitled session".to_owned()
    } else {
        linked.title.clone()
    };
    let mut about = match linked.source {
        IssueLinkSource::Manual | IssueLinkSource::Unknown => "Linked by hand".to_owned(),
        IssueLinkSource::Created => "Started from this issue".to_owned(),
        IssueLinkSource::Referenced => "Referenced in a prompt".to_owned(),
        IssueLinkSource::Agent => "Linked by its agent".to_owned(),
    };
    if let Some(remote) = linked.session.origin.remote_name() {
        about.push_str(&format!(" · on {}", plain::one_line(remote)));
    }
    if linked.changing {
        "Changing its link…".clone_into(&mut about);
    }
    let open = kit
        .interactive(card(&item, kit).child(words(title.clone(), about.clone(), kit)))
        .role("button")
        .focusable(true)
        .label(format!("Open {title}"))
        .description(about)
        .on_press(does(IssuesAct::Inspect(item)))
        .grow(1.0)
        .shrink();
    row()
        .w_full()
        .min_w(0.0)
        .gap(2.0)
        .center_y()
        .child(open)
        .child(
            parts::icon_act(
                kit.glyph.close,
                "Unlink session",
                unlink_key(linked),
                IssuesAct::Unlink(linked.session.clone()),
                kit,
            )
            .label(format!("Unlink {title}")),
        )
}

fn card(item: &InspectorItem, kit: &Kit) -> El {
    row()
        .key(item_key(item))
        .w_full()
        .min_w(0.0)
        .px(9.0)
        .py(7.0)
        .gap(8.0)
        .radius(kit.radius.md)
        .border(1.0, kit.c.border_muted)
}

fn words(title: String, about: String, kit: &Kit) -> El {
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(1.0)
        .child(
            text(title)
                .font(kit.ty.ui)
                .color(kit.c.text_base)
                .truncate()
                .min_w(0.0),
        )
        .child(parts::quiet(about, kit).truncate().min_w(0.0))
}
