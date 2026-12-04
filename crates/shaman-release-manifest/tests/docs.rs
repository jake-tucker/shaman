//! The hardware checklist a release built for a Release Track is signed off against before it is published, which
//! `docs/release-signing.md` sends its reader to and which links back to it.

use std::path::Path;

fn doc(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn the_hardware_checklist_covers_what_only_hardware_shows() {
    let checklist = doc("docs/validation/0996-auto-update.md");
    for required in [
        "Last passed:",
        "## When to run it",
        "## Before publishing",
        "(../release-signing.md)",
        "verify-draft",
        "updater-test-override",
        // The four checks #950 left undetermined.
        "## The four checks no documentation settles",
        "App Management",
        "com.apple.quarantine",
        "Smart App Control",
        "no console window",
        // A real upgrade on each platform, and a rollback.
        "## macOS",
        "## Windows",
        "## Linux",
        "## Rolling back",
    ] {
        assert!(
            checklist.contains(required),
            "docs/validation/0996-auto-update.md is missing `{required}`"
        );
    }
    assert!(
        doc("docs/release-signing.md").contains("docs/validation/0996-auto-update.md"),
        "docs/release-signing.md must send its reader to the hardware checklist"
    );
}
