//! What the TUI says as it leaves a Server of another release, which speaks a
//! wire it does not: which side to update, in a terminal's words, and never
//! either side's number.

use shaman::{
    managed_client::{AnotherRelease, ManagedEvent},
    tui::{Application, ApplicationEvent},
};

#[test]
fn the_tui_leaves_a_server_of_another_release_naming_the_side_to_update() {
    for (release, said) in [
        (
            AnotherRelease::Updated,
            "Shaman was updated. Run `shaman` again.",
        ),
        (
            AnotherRelease::ServerNewer,
            "A newer Shaman is running on this machine. Update this `shaman`.",
        ),
        (
            AnotherRelease::ServerOlder,
            "An older `shaman` started on this machine. Update that one, then run `shaman` again.",
        ),
    ] {
        let mut application = Application::default();
        let left = application
            .handle_event(ApplicationEvent::Managed(ManagedEvent::AnotherRelease(
                release,
            )))
            .expect_err("the TUI cannot go on with a Server of another release");
        assert_eq!(format!("{left:?}"), said, "{release:?}");
    }
}
