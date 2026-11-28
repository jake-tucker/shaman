//! Which side a Client of another release than its Server names, and that
//! neither form of its words shows a number.

use shaman_protocol::{PROTOCOL_VERSION, ServerIdentity};

use super::AnotherRelease;

const EVERY: [AnotherRelease; 3] = [
    AnotherRelease::Updated,
    AnotherRelease::ServerNewer,
    AnotherRelease::ServerOlder,
];

/// A Server of the build `build`, speaking `protocol_version`.
fn server(build: &str, protocol_version: u32) -> ServerIdentity {
    ServerIdentity {
        instance_id: shaman_protocol::SessionId::new().as_uuid(),
        pid: 1,
        protocol_version,
        build_identity: build.to_owned(),
    }
}

#[test]
fn a_shaman_on_disk_of_the_servers_build_says_shaman_was_updated_whichever_wire_is_newer() {
    for wire in [PROTOCOL_VERSION - 1, PROTOCOL_VERSION + 1] {
        assert_eq!(
            AnotherRelease::between(Some("shaman@served"), &server("shaman@served", wire)),
            AnotherRelease::Updated
        );
    }
}

#[test]
fn a_shaman_on_disk_of_another_build_names_whichever_side_is_older() {
    for on_disk in [Some("shaman@on-disk"), None] {
        assert_eq!(
            AnotherRelease::between(on_disk, &server("shaman@served", PROTOCOL_VERSION + 1)),
            AnotherRelease::ServerNewer,
            "{on_disk:?}"
        );
        assert_eq!(
            AnotherRelease::between(on_disk, &server("shaman@served", PROTOCOL_VERSION - 1)),
            AnotherRelease::ServerOlder,
            "{on_disk:?}"
        );
    }
}

#[test]
fn a_window_says_the_desktop_apps_three_sentences() {
    assert_eq!(
        EVERY.map(AnotherRelease::in_a_window),
        [
            "Shaman was updated. Quit and open it again.",
            "A newer Shaman is running on this machine. Update this app.",
            "An older `shaman` started on this machine. Update that one, then open Shaman again.",
        ]
    );
}

#[test]
fn a_terminal_says_the_same_three_with_no_app_in_them() {
    assert_eq!(
        EVERY.map(AnotherRelease::in_a_terminal),
        [
            "Shaman was updated. Run `shaman` again.",
            "A newer Shaman is running on this machine. Update this `shaman`.",
            "An older `shaman` started on this machine. Update that one, then run `shaman` again.",
        ]
    );
    for release in EVERY {
        assert!(!release.in_a_terminal().contains("app"), "{release:?}");
    }
}

#[test]
fn neither_form_shows_a_number_or_says_version() {
    for words in EVERY
        .iter()
        .flat_map(|release| [release.in_a_window(), release.in_a_terminal()])
    {
        assert!(!words.contains(|c: char| c.is_ascii_digit()), "{words}");
        assert!(!words.to_lowercase().contains("version"), "{words}");
        assert!(!words.to_lowercase().contains("protocol"), "{words}");
    }
}
