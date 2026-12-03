//! A Session a Sidekick began is listed as any Session is: its own row in the
//! Sidebar and in the Session picker, rooted where it works, carrying its own
//! Standing — whatever `sidekick.hideSubsessions` says, which no Client reads
//! any more — and its Sidekick's row speaks for the Sidekick's Session alone.

use std::{
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::tui_rendering::support::{
    SIDEBAR_WIDE, connected_application, connected_application_homed, deliver_settings,
    drawn_in_sidebar, listed_session, rendered_application_rows_at, sidebar_column, workspace_dir,
};
use shaman::{
    protocol::{
        AsideSettings, AsideVisibility, Author, EffectiveSettings, SessionId, SessionListItem,
        SessionStatus, SessionTimestamp, SidebarSettings, SidebarVisibility, SidekickSettings,
    },
    tui::{
        ApplicationEvent, ApplicationTransition, CommandId, SemanticCommandId, SessionListScope,
        SessionListSurface,
    },
};

/// Tall enough that every row these listings hold is drawn.
const TALL: u16 = 40;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("read the clock")
        .as_millis()
        .try_into()
        .expect("the clock fits a session timestamp")
}

/// A Sidekick's own Session, in a Sidekick Workspace beneath `root`, and a
/// Session it began, at work in `root` itself for five minutes.
fn sidekick_and_what_it_began(root: &Path) -> Vec<SessionListItem> {
    let sidekick = SessionId::new();
    let own = listed_session(
        sidekick,
        "Sidekick at work",
        &root.join("sidekick"),
        2,
        now(),
    );
    let SessionListItem::Readable(mut began) =
        listed_session(SessionId::new(), "Fixing the parser", root, 3, now())
    else {
        unreachable!("the fixture builds a readable session");
    };
    began.session.begun_by = Some(Author::Sidekick {
        session_id: sidekick,
        title: "Sidekick at work".to_owned(),
    });
    began.session.status = SessionStatus::Active;
    began.session.working_since = Some(SessionTimestamp(now().saturating_sub(5 * 60 * 1_000)));
    vec![own, SessionListItem::Readable(began)]
}

/// Settings asking for Subsessions hidden, as an unmigrated Config Document
/// may still say, with the Sidebar shown or not.
fn hiding(sidebar: SidebarVisibility) -> EffectiveSettings {
    EffectiveSettings {
        sidebar: SidebarSettings {
            initial_visibility: sidebar,
            ..SidebarSettings::default()
        },
        aside: AsideSettings {
            initial_visibility: AsideVisibility::Hidden,
            ..AsideSettings::default()
        },
        sidekick: SidekickSettings {
            hide_subsessions: true,
        },
        ..EffectiveSettings::default()
    }
}

#[test]
fn the_sidebar_lists_a_session_a_sidekick_began_as_a_row_of_its_own() {
    let workspace = workspace_dir();
    let root = workspace.path();
    let mut application = connected_application(root);
    let ApplicationTransition::ListSessions(request) =
        deliver_settings(&mut application, hiding(SidebarVisibility::Shown))
    else {
        panic!("a sidebar coming into view asks for its sessions");
    };
    assert_eq!(request.surface(), SessionListSurface::Sidebar);
    assert_eq!(
        request.outlook(),
        &shaman::protocol::Outlook::Local,
        "it asks the outlook alone, with no sidekicks of another server beside it"
    );
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: sidekick_and_what_it_began(root),
        })
        .expect("hydrate the sidebar");

    let rows = rendered_application_rows_at(&application, SIDEBAR_WIDE, TALL);
    assert!(drawn_in_sidebar(&rows, "Fixing the parser"), "{rows:#?}");
    assert!(drawn_in_sidebar(&rows, "Sidekick at work"), "{rows:#?}");
    let lines = rows
        .iter()
        .map(|row| sidebar_column(row))
        .collect::<Vec<_>>();
    let slot = |title: &str| {
        let at = lines
            .iter()
            .position(|line| line.contains(title))
            .unwrap_or_else(|| panic!("the sidebar drew no row titled {title:?}: {lines:#?}"));
        lines[at - 1].clone()
    };
    assert!(
        slot("Fixing the parser").ends_with("Working 5m"),
        "the session's work is said on its own row: {lines:#?}"
    );
    assert!(
        !slot("Sidekick at work").contains("Working"),
        "and nothing of it rolls up onto its sidekick's: {lines:#?}"
    );
}

#[test]
fn the_session_picker_lists_a_session_a_sidekick_began_as_a_row_of_its_own() {
    let workspace = workspace_dir();
    let root = workspace.path();
    // Homed at the fixture root, so every path the fixed-width picker draws
    // is short on every platform and leaves the Titles whole.
    let mut application = connected_application_homed(root);
    assert_eq!(
        deliver_settings(&mut application, hiding(SidebarVisibility::Hidden)),
        ApplicationTransition::Continue
    );

    let ApplicationTransition::ListSessions(request) = application
        .handle_event(ApplicationEvent::Command(CommandId::InvokeSemantic(
            SemanticCommandId::SessionList,
        )))
        .expect("open the session picker")
    else {
        panic!("the session picker asks for its sessions");
    };
    assert_eq!(
        request.scope(),
        &SessionListScope::CurrentWorkspace(root.to_owned().into()),
        "the server narrows to the current workspace, as nothing is hidden"
    );
    application
        .handle_event(ApplicationEvent::SessionsListed {
            request,
            sessions: sidekick_and_what_it_began(root)
                .into_iter()
                .filter(|session| session.workspace().is_some_and(|at| at.path == root))
                .collect(),
        })
        .expect("answer the session picker");

    let screen = rendered_application_rows_at(&application, 160, TALL).join("\n");
    assert!(screen.contains("Fixing the parser"), "{screen}");
    assert!(
        !screen.contains("Sidekick at work"),
        "its sidekick, rooted elsewhere, is not carried into the current workspace: {screen}"
    );
}
