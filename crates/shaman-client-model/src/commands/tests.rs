use std::collections::HashSet;

use super::*;
use crate::chord::Platform;

/// Every terminal binding the catalog declares, as the TUI has always
/// answered to them: the command, whether its key follows the Leader, the
/// key, and how a reader is told it.
const TERMINAL_BINDINGS: [(SemanticCommandId, bool, Chord, &str); 20] = [
    (
        SemanticCommandId::ApprovalPostureCycle,
        false,
        Chord::ctrl('g'),
        "Ctrl+G",
    ),
    (
        SemanticCommandId::ApprovalPostureOpen,
        true,
        Chord::plain('p'),
        "Ctrl+X P",
    ),
    (
        SemanticCommandId::ApprovalOpen,
        false,
        Chord::ctrl('y'),
        "Ctrl+Y",
    ),
    (
        SemanticCommandId::QuestionnaireOpen,
        false,
        Chord::ctrl('q'),
        "Ctrl+Q",
    ),
    (
        SemanticCommandId::ThemeList,
        true,
        Chord::plain('t'),
        "Ctrl+X T",
    ),
    (
        SemanticCommandId::ModelList,
        true,
        Chord::plain('m'),
        "Ctrl+X M",
    ),
    (
        SemanticCommandId::ModelOptions,
        true,
        Chord::plain('o'),
        "Ctrl+X O",
    ),
    (
        SemanticCommandId::ModelOptionReasoningCycle,
        false,
        Chord::ctrl('t'),
        "Ctrl+T",
    ),
    (
        SemanticCommandId::SessionList,
        true,
        Chord::plain('l'),
        "Ctrl+X L",
    ),
    (
        SemanticCommandId::WorkspaceList,
        true,
        Chord::plain('w'),
        "Ctrl+X W",
    ),
    (
        SemanticCommandId::WorkspaceBrowse,
        true,
        Chord::plain('b'),
        "Ctrl+X B",
    ),
    (
        SemanticCommandId::TranscriptFoldsToggle,
        true,
        Chord::plain('f'),
        "Ctrl+X F",
    ),
    (
        SemanticCommandId::TranscriptGroupsToggle,
        true,
        Chord::plain('g'),
        "Ctrl+X G",
    ),
    (
        SemanticCommandId::SessionNew,
        true,
        Chord::plain('n'),
        "Ctrl+X N",
    ),
    (
        SemanticCommandId::SidebarToggle,
        false,
        Chord::ctrl('b'),
        "Ctrl+B",
    ),
    (
        SemanticCommandId::ComposerClipboardPaste,
        false,
        Chord::ctrl('v'),
        "Ctrl+V",
    ),
    (
        SemanticCommandId::ComposerPasteExpand,
        true,
        Chord::plain('e'),
        "Ctrl+X E",
    ),
    (
        SemanticCommandId::AsideToggle,
        true,
        Chord::plain('a'),
        "Ctrl+X A",
    ),
    (
        SemanticCommandId::RemoteRetry,
        true,
        Chord::plain('r'),
        "Ctrl+X R",
    ),
    (
        SemanticCommandId::SettingsOpen,
        true,
        Chord::plain(','),
        "Ctrl+X ,",
    ),
];

#[test]
fn every_terminal_binding_is_declared_as_it_always_was() {
    for (id, after_leader, chord, label) in TERMINAL_BINDINGS {
        assert_eq!(
            descriptor(id).terminal,
            Some(TerminalBinding {
                after_leader,
                chord,
                label,
            }),
            "{} declares {label}",
            id.as_str()
        );
    }
}

#[test]
fn no_command_has_a_terminal_binding_but_those_it_always_had() {
    let bound = descriptors()
        .filter(|command| command.terminal.is_some())
        .map(|command| command.id)
        .collect::<HashSet<_>>();
    let expected = TERMINAL_BINDINGS
        .iter()
        .map(|(id, ..)| *id)
        .collect::<HashSet<_>>();

    assert_eq!(bound, expected);
}

#[test]
fn no_two_commands_share_a_terminal_binding_and_none_takes_the_leader() {
    let mut seen = HashSet::new();
    for command in descriptors() {
        let Some(binding) = command.terminal else {
            continue;
        };
        assert!(
            seen.insert((binding.after_leader, binding.chord)),
            "{} shares {}",
            command.id.as_str(),
            binding.label
        );
        assert!(
            binding.after_leader || binding.chord != LEADER,
            "{} is bound to the Leader",
            command.id.as_str()
        );
    }
    assert_eq!(LEADER, Chord::ctrl('x'));
}

#[test]
fn a_terminal_binding_is_written_with_ctrl_itself_and_reads_alike_everywhere() {
    for command in descriptors() {
        let Some(binding) = command.terminal else {
            continue;
        };
        for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
            assert_eq!(binding.chord.on(platform), binding.chord);
        }
    }
}

#[test]
fn every_command_has_one_descriptor_and_one_semantic_id() {
    let mut ids = HashSet::new();
    for command in descriptors() {
        assert_eq!(
            descriptor(command.id).id.as_str(),
            command.id.as_str(),
            "{} is described once",
            command.id.as_str()
        );
        assert!(
            ids.insert(command.id.as_str()),
            "{} is declared twice",
            command.id.as_str()
        );
    }
}

#[test]
fn a_command_carrying_invocation_data_is_described_whatever_it_carries() {
    for id in [
        SemanticCommandId::SidebarWidthSet { columns: 40 },
        SemanticCommandId::PointerClick {
            modifiers: Modifiers::SHIFT,
        },
        SemanticCommandId::MetricsBucketSelect { bucket: 7 },
        SemanticCommandId::MetricsPanelItemOpen {
            panel: InsightsPanel::Tools,
            item: 3,
        },
    ] {
        assert_eq!(descriptor(id).id.as_str(), id.as_str());
    }
    assert_eq!(
        SemanticCommandId::MetricsRangeSelect(MetricsRange::Year).as_str(),
        "metrics.range.year"
    );
    assert_eq!(
        SemanticCommandId::SettingsNumericInsert(NumericDigit::Seven).as_str(),
        "settings.numeric.insert.7"
    );
    assert_eq!(
        descriptor(SemanticCommandId::SettingsNumericInsert(
            NumericDigit::Seven
        ))
        .title,
        "Insert 7"
    );
    assert_eq!(NumericDigit::from_char('7'), Some(NumericDigit::Seven));
    assert_eq!(NumericDigit::from_char('x'), None);
    assert_eq!(NumericDigit::Seven.as_char(), '7');
}

#[test]
fn no_two_slash_commands_answer_to_one_name() {
    let mut names = HashSet::new();
    for command in descriptors() {
        let Some(slash) = command.slash else {
            continue;
        };
        for name in std::iter::once(slash.name).chain(slash.aliases.iter().copied()) {
            assert!(names.insert(name), "/{name} answers twice");
        }
    }
}

#[test]
fn a_draft_spelling_a_command_that_takes_text_invokes_it_with_what_follows() {
    assert_eq!(
        slash_text_invocation("/compact"),
        Some((SemanticCommandId::SessionCompact, None))
    );
    assert_eq!(
        slash_text_invocation("/compact   "),
        Some((SemanticCommandId::SessionCompact, None))
    );
    assert_eq!(
        slash_text_invocation("/compact keep the parser notes\nand the rest "),
        Some((
            SemanticCommandId::SessionCompact,
            Some("keep the parser notes\nand the rest".to_owned())
        ))
    );
    // A command that takes no text is the composer's ordinary business, and
    // so is a name only begun.
    assert_eq!(slash_text_invocation("/models"), None);
    assert_eq!(slash_text_invocation("/compa"), None);
    assert_eq!(slash_text_invocation("compact"), None);
}

#[test]
fn a_draft_spelling_no_command_is_refused_unless_it_reads_as_a_path() {
    assert_eq!(unknown_slash_command("/zzzz"), Some("zzzz"));
    assert_eq!(unknown_slash_command("/zzzz and some text"), Some("zzzz"));
    assert_eq!(unknown_slash_command("/tmp/build.log is empty"), None);
    assert_eq!(unknown_slash_command("//"), None);
    assert_eq!(unknown_slash_command("/"), None);
    assert_eq!(unknown_slash_command("/models"), None);
    assert_eq!(unknown_slash_command("/approvals"), None, "an alias");
    assert_eq!(unknown_slash_command("models"), None);
}

#[test]
fn a_window_reaches_new_session_by_the_primary_modifier_and_n_on_every_platform() {
    use crate::chord::{Key, Modifiers};
    for (platform, held) in [
        (Platform::MacOs, Modifiers::COMMAND),
        (Platform::Windows, Modifiers::CONTROL),
        (Platform::Linux, Modifiers::CONTROL),
    ] {
        let chords: Vec<_> = window_chords(platform).collect();
        assert!(
            chords.contains(&(
                SemanticCommandId::SessionNew,
                Chord::new(Key::Char('n'), held)
            )),
            "{platform:?}: {chords:?}"
        );
        assert!(
            chords.contains(&(
                SemanticCommandId::ApprovalOpen,
                Chord::new(Key::Char('i'), held)
            )),
            "{platform:?}: {chords:?}"
        );
        let distinct: HashSet<_> = chords.iter().map(|(_, chord)| *chord).collect();
        assert_eq!(
            distinct.len(),
            chords.len(),
            "{platform:?}: one command a chord"
        );
    }
}
