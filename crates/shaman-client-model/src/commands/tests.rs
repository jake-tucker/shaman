use std::collections::HashSet;

use super::*;
use crate::chord::Platform;

/// Every terminal binding the catalog declares, as the TUI has always
/// answered to them (plus `QueuedPromptsOpen`, promoted from a bare leader
/// binding): the command, whether its key follows the Leader, the key, and how
/// a reader is told it.
const TERMINAL_BINDINGS: [(SemanticCommandId, bool, Chord, &str); 27] = [
    (
        SemanticCommandId::ConnectOpen,
        true,
        Chord::plain('s'),
        "Ctrl+X S",
    ),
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
    (
        SemanticCommandId::QueuedPromptsOpen,
        true,
        Chord::plain('q'),
        "Ctrl+X Q",
    ),
    (
        SemanticCommandId::IssuesToggle,
        true,
        Chord::plain('i'),
        "Ctrl+X I",
    ),
    (
        SemanticCommandId::LinksToggle,
        true,
        Chord::plain('k'),
        "Ctrl+X K",
    ),
    (
        SemanticCommandId::GitActionsToggle,
        true,
        Chord::plain('c'),
        "Ctrl+X C",
    ),
    (
        SemanticCommandId::CommandPaletteOpen,
        true,
        Chord::plain('/'),
        "Ctrl+X /",
    ),
    (
        SemanticCommandId::DiagramSourceToggle,
        true,
        Chord::plain('d'),
        "Ctrl+X D",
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
fn slash_command_invocation_matches_text_and_bare_commands_by_exact_catalog_rules() {
    assert_eq!(
        slash_command_invocation("/compact"),
        Some(SemanticCommandId::SessionCompact)
    );
    assert_eq!(
        slash_command_invocation("/compact keep the parser notes"),
        Some(SemanticCommandId::SessionCompact)
    );
    assert_eq!(
        slash_command_invocation("/models"),
        Some(SemanticCommandId::ModelList)
    );
    assert_eq!(
        slash_command_invocation("/models   "),
        Some(SemanticCommandId::ModelList)
    );
    assert_eq!(
        slash_command_invocation("/approvals"),
        Some(SemanticCommandId::ApprovalPostureOpen)
    );
    // Commands that take no text do not match when trailing text follows.
    assert_eq!(slash_command_invocation("/models extra"), None);
    assert_eq!(slash_command_invocation("/MODELS"), None);
    assert_eq!(slash_command_invocation("/tmp/build.log"), None);
    assert_eq!(slash_command_invocation("compact"), None);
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
fn bare_slash_commands_and_their_aliases_resolve_cleanly() {
    assert_eq!(
        slash_command_invocation("/models"),
        Some(SemanticCommandId::ModelList)
    );
    assert_eq!(
        slash_command_invocation("/mo "),
        Some(SemanticCommandId::ModelList)
    );
    assert_eq!(
        slash_command_invocation(" /mo "),
        None,
        "leading whitespace is an ordinary prompt"
    );
    assert_eq!(
        slash_command_invocation("/options"),
        Some(SemanticCommandId::ModelOptions)
    );
    assert_eq!(
        slash_command_invocation("/variants"),
        Some(SemanticCommandId::ModelOptions)
    );
    assert_eq!(
        slash_command_invocation("/posture"),
        Some(SemanticCommandId::ApprovalPostureOpen)
    );
    assert_eq!(
        slash_command_invocation("/approvals"),
        Some(SemanticCommandId::ApprovalPostureOpen)
    );
    assert_eq!(
        slash_command_invocation("/pair"),
        Some(SemanticCommandId::PairOpen)
    );
    assert_eq!(slash_command_invocation("/models extra"), None);
    assert_eq!(slash_command_invocation("models"), None);
    assert_eq!(slash_command_invocation("/"), None);
}

#[test]
fn every_window_chord_matches_the_specs_table_on_every_platform() {
    use crate::chord::{Key, Modifiers};

    for (platform, primary) in [
        (Platform::MacOs, Modifiers::COMMAND),
        (Platform::Windows, Modifiers::CONTROL),
        (Platform::Linux, Modifiers::CONTROL),
    ] {
        let chords: Vec<_> = window_chords(platform).collect();
        let mut expected = vec![
            (
                SemanticCommandId::SidebarToggle,
                Chord::new(Key::Char('b'), primary),
            ),
            (
                SemanticCommandId::AsideToggle,
                Chord::new(Key::Char('b'), primary | Modifiers::SHIFT),
            ),
            (
                SemanticCommandId::IssuesToggle,
                Chord::new(Key::Char('i'), primary | Modifiers::SHIFT),
            ),
            (
                SemanticCommandId::SessionNew,
                Chord::new(Key::Char('n'), primary),
            ),
            (
                SemanticCommandId::SessionList,
                Chord::new(Key::Char('l'), primary),
            ),
            (
                SemanticCommandId::WorkspaceList,
                Chord::new(Key::Char('o'), primary),
            ),
            (
                SemanticCommandId::ModelList,
                Chord::new(Key::Char('m'), primary | Modifiers::SHIFT),
            ),
            (
                SemanticCommandId::ModelOptionReasoningCycle,
                Chord::new(Key::Char('t'), primary),
            ),
            (
                SemanticCommandId::ApprovalPostureCycle,
                Chord::new(Key::Char('g'), primary),
            ),
            (
                SemanticCommandId::ApprovalOpen,
                Chord::new(Key::Char('i'), primary),
            ),
            (
                SemanticCommandId::ComposerPasteExpand,
                Chord::new(Key::Char('e'), primary),
            ),
            (
                SemanticCommandId::RemoteRetry,
                Chord::new(Key::Char('r'), primary),
            ),
            (
                SemanticCommandId::SettingsOpen,
                Chord::new(Key::Char(','), primary),
            ),
            (
                SemanticCommandId::CommandPaletteOpen,
                Chord::new(Key::Char('p'), primary | Modifiers::SHIFT),
            ),
            (
                SemanticCommandId::NetworkMapBack,
                Chord::new(Key::Left, Modifiers::ALT),
            ),
            (
                SemanticCommandId::NetworkMapForward,
                Chord::new(Key::Right, Modifiers::ALT),
            ),
            (
                SemanticCommandId::NetworkMapSearch,
                Chord::new(Key::Char('f'), primary),
            ),
            (
                SemanticCommandId::NetworkMapResetLayout,
                Chord::new(Key::Char('0'), primary),
            ),
        ];
        if platform == Platform::MacOs {
            expected.push((
                SemanticCommandId::ApplicationExit,
                Chord::new(Key::Char('q'), primary),
            ));
        }

        let actual_set: HashSet<_> = chords.iter().copied().collect();
        let expected_set: HashSet<_> = expected.iter().copied().collect();
        assert_eq!(actual_set, expected_set, "{platform:?}");

        let distinct: HashSet<_> = chords.iter().map(|(_, chord)| *chord).collect();
        assert_eq!(
            distinct.len(),
            chords.len(),
            "{platform:?}: one command a chord"
        );

        // ⌘K and ⌘P stay unbound on every platform.
        for unbound in ['k', 'p'] {
            assert!(
                !distinct.contains(&Chord::new(Key::Char(unbound), primary)),
                "{platform:?}: primary+{unbound} stays unbound"
            );
        }
        // Off macOS there is no quit (Ctrl+Q) or close (Ctrl+W) chord.
        if platform != Platform::MacOs {
            for unbound in ['q', 'w'] {
                assert!(
                    !distinct.contains(&Chord::new(Key::Char(unbound), primary)),
                    "{platform:?}: Ctrl+{unbound} stays unbound off macOS"
                );
            }
        }
    }
}

#[test]
fn every_listed_command_declares_its_group_and_matches_the_specs_table_order() {
    let expected = [
        // Session (17)
        (SemanticCommandId::SessionNew, CommandGroup::Session),
        (SemanticCommandId::SessionSidekick, CommandGroup::Session),
        (SemanticCommandId::SessionList, CommandGroup::Session),
        (SemanticCommandId::SessionSettle, CommandGroup::Session),
        (SemanticCommandId::SessionRename, CommandGroup::Session),
        (SemanticCommandId::SessionMove, CommandGroup::Session),
        (SemanticCommandId::SessionDelete, CommandGroup::Session),
        (SemanticCommandId::SessionCompact, CommandGroup::Session),
        (SemanticCommandId::SessionContext, CommandGroup::Session),
        (SemanticCommandId::LinksToggle, CommandGroup::Session),
        (SemanticCommandId::LinkAdd, CommandGroup::Session),
        (SemanticCommandId::WatchesOpen, CommandGroup::Session),
        (SemanticCommandId::Watch, CommandGroup::Session),
        (SemanticCommandId::PullRequestUnwatch, CommandGroup::Session),
        (SemanticCommandId::QueuedPromptsOpen, CommandGroup::Session),
        (SemanticCommandId::ApprovalOpen, CommandGroup::Session),
        (SemanticCommandId::SubagentBrowse, CommandGroup::Session),
        // Workspace (10)
        (SemanticCommandId::WorkspaceList, CommandGroup::Workspace),
        (SemanticCommandId::WorkspaceBrowse, CommandGroup::Workspace),
        (SemanticCommandId::WorktreeList, CommandGroup::Workspace),
        (SemanticCommandId::GitActionsToggle, CommandGroup::Workspace),
        (
            SemanticCommandId::GitCommitPushPullRequest,
            CommandGroup::Workspace,
        ),
        (SemanticCommandId::GitCommitPush, CommandGroup::Workspace),
        (SemanticCommandId::GitCommit, CommandGroup::Workspace),
        (SemanticCommandId::GitPush, CommandGroup::Workspace),
        (SemanticCommandId::GitPullRequest, CommandGroup::Workspace),
        (
            SemanticCommandId::PullRequestCheckout,
            CommandGroup::Workspace,
        ),
        // Agent (3)
        (SemanticCommandId::ModelList, CommandGroup::Agent),
        (
            SemanticCommandId::ModelOptionReasoningCycle,
            CommandGroup::Agent,
        ),
        (SemanticCommandId::ApprovalPostureCycle, CommandGroup::Agent),
        // View (9)
        (SemanticCommandId::CommandPaletteOpen, CommandGroup::View),
        (SemanticCommandId::SidebarToggle, CommandGroup::View),
        (SemanticCommandId::AsideToggle, CommandGroup::View),
        (SemanticCommandId::SidebarScopeChoose, CommandGroup::View),
        (SemanticCommandId::MetricsShow, CommandGroup::View),
        (SemanticCommandId::IssuesToggle, CommandGroup::View),
        (SemanticCommandId::NetworkMapToggle, CommandGroup::View),
        (SemanticCommandId::TranscriptFocus, CommandGroup::View),
        (SemanticCommandId::TranscriptFoldsToggle, CommandGroup::View),
        (
            SemanticCommandId::TranscriptGroupsToggle,
            CommandGroup::View,
        ),
        (SemanticCommandId::ComposerPasteExpand, CommandGroup::View),
        // App (9)
        (SemanticCommandId::SettingsOpen, CommandGroup::App),
        (SemanticCommandId::UpdateOpen, CommandGroup::App),
        (SemanticCommandId::UpdateCheck, CommandGroup::App),
        (SemanticCommandId::RelayOpen, CommandGroup::App),
        (SemanticCommandId::WslOpen, CommandGroup::App),
        (SemanticCommandId::OnboardingOpen, CommandGroup::App),
        (SemanticCommandId::RemoteRetry, CommandGroup::App),
        (SemanticCommandId::ServerRestart, CommandGroup::App),
        (SemanticCommandId::ApplicationExit, CommandGroup::App),
        (SemanticCommandId::ConnectOpen, CommandGroup::App),
        (SemanticCommandId::RemoteAccessOpen, CommandGroup::App),
        (SemanticCommandId::PeersOpen, CommandGroup::App),
        (SemanticCommandId::PairOpen, CommandGroup::App),
        (SemanticCommandId::ServeOpen, CommandGroup::App),
        (SemanticCommandId::InviteComputer, CommandGroup::App),
        (SemanticCommandId::ServeInvitePhone, CommandGroup::App),
    ];

    let actual: Vec<_> = listed_commands()
        .map(|command| (command.id, command.group().expect("listed has a group")))
        .collect();
    assert_eq!(actual, expected);

    // Both clients draw their listed commands from this one order.
    let flagged: HashSet<_> = descriptors()
        .filter(|command| command.is_listed())
        .map(|command| command.id)
        .collect();
    let ordered: HashSet<_> = all_listings().map(|cmd| cmd.id).collect();
    assert_eq!(ordered.len(), all_listings().count());
    assert_eq!(flagged, ordered);
}

#[test]
fn toggle_commands_declare_both_titles_and_window_only_titles_override_on_desktop() {
    for (id, to_enable, to_disable) in [
        (
            SemanticCommandId::SessionSettle,
            "Settle session",
            "Unsettle session",
        ),
        (
            SemanticCommandId::SidebarToggle,
            "Show sidebar",
            "Hide sidebar",
        ),
        (SemanticCommandId::AsideToggle, "Show aside", "Hide aside"),
        (
            SemanticCommandId::TranscriptFoldsToggle,
            "Expand all folds",
            "Collapse all folds",
        ),
        (
            SemanticCommandId::TranscriptGroupsToggle,
            "Expand all groups",
            "Collapse all groups",
        ),
    ] {
        let listed = descriptor(id).listed.expect("listed toggle command");
        assert_eq!(
            listed.toggle_titles,
            Some(ToggleTitles {
                to_enable,
                to_disable,
            }),
            "{}",
            id.as_str()
        );
    }

    assert_eq!(
        descriptor(SemanticCommandId::ApplicationExit).title_for(ClientKind::Tui),
        "Exit Shaman"
    );
    assert_eq!(
        descriptor(SemanticCommandId::ApplicationExit).title_for(ClientKind::Desktop),
        "Quit Shaman"
    );
    assert_eq!(
        descriptor(SemanticCommandId::ApprovalOpen).title_for(ClientKind::Desktop),
        "Open the pending intervention"
    );
    assert_eq!(
        descriptor(SemanticCommandId::ModelList).title_for(ClientKind::Desktop),
        "Choose model and posture"
    );
}

#[test]
fn only_what_opens_over_the_issues_browser_leaves_it_standing() {
    let stands = descriptors()
        .filter(|command| command.over_issues == OverIssues::Stands)
        .map(|command| command.id)
        .collect::<HashSet<_>>();
    assert_eq!(
        stands,
        HashSet::from([
            SemanticCommandId::IssuesToggle,
            SemanticCommandId::CommandPaletteOpen,
            SemanticCommandId::SidebarToggle,
            SemanticCommandId::AsideToggle,
            SemanticCommandId::SettingsOpen,
            SemanticCommandId::SettingsIntegrationsOpen,
            SemanticCommandId::UpdateOpen,
            SemanticCommandId::UpdateCheck,
            SemanticCommandId::WslOpen,
            SemanticCommandId::ServerRestart,
            SemanticCommandId::RemoteRetry,
            SemanticCommandId::ApplicationExit,
            SemanticCommandId::WorkspaceList,
            SemanticCommandId::MetricsRefresh,
            SemanticCommandId::MetricsClose,
            SemanticCommandId::NetworkMapBack,
            SemanticCommandId::NetworkMapForward,
            SemanticCommandId::NetworkMapSearch,
            SemanticCommandId::NetworkMapZoomIn,
            SemanticCommandId::NetworkMapZoomOut,
            SemanticCommandId::NetworkMapFitAll,
            SemanticCommandId::NetworkMapResetLayout,
            SemanticCommandId::NetworkMapCentre,
            SemanticCommandId::NetworkMapFocusSelection,
            SemanticCommandId::NetworkMapShowGraph,
            SemanticCommandId::NetworkMapShowList,
            SemanticCommandId::DiagramExpand,
            SemanticCommandId::DiagramSourceToggle,
            SemanticCommandId::DiagramCopySource,
            SemanticCommandId::DiagramCopyImage,
            SemanticCommandId::DiagramSaveSvg,
            SemanticCommandId::DiagramSavePng,
            SemanticCommandId::DiagramViewerZoomIn,
            SemanticCommandId::DiagramViewerZoomOut,
            SemanticCommandId::DiagramViewerFit,
            SemanticCommandId::DiagramViewerReset,
            SemanticCommandId::DiagramViewerClose,
            SemanticCommandId::VisualOpen,
            SemanticCommandId::VisualActivate,
            SemanticCommandId::VisualRestart,
            SemanticCommandId::VisualFocus,
            SemanticCommandId::VisualFocusRelease,
            SemanticCommandId::VisualCopyDescription,
            SemanticCommandId::VisualViewerClose,
            SemanticCommandId::VisualSaveHtml,
            SemanticCommandId::VisualViewSource,
            SemanticCommandId::VisualCopySource,
            SemanticCommandId::VisualCopyImage,
            SemanticCommandId::VisualSavePng,
        ])
    );
}

#[test]
fn client_only_commands_declare_their_client() {
    let tui_slash: HashSet<_> = tui_slash_commands().map(|command| command.id).collect();
    let expected_tui_slash: HashSet<_> = [SemanticCommandId::ThemeList].into_iter().collect();
    assert_eq!(tui_slash, expected_tui_slash);

    let metrics = descriptor(SemanticCommandId::MetricsShow);
    assert_eq!(metrics.only, None);
    assert!(metrics.offered_to(ClientKind::Tui));
    assert!(metrics.offered_to(ClientKind::Desktop));
    assert!(metrics.listed.is_some());

    for id in expected_tui_slash {
        let command = descriptor(id);
        assert_eq!(command.only, Some(ClientKind::Tui), "{}", id.as_str());
        assert!(command.offered_to(ClientKind::Tui));
        assert!(!command.offered_to(ClientKind::Desktop));
        let message =
            tui_command_unavailable_message(id).expect("every TUI slash command has a message");
        assert!(
            message.contains("isn't in the desktop app yet"),
            "{id:?}: {message}"
        );
    }
    assert!(tui_command_unavailable_message(SemanticCommandId::RelayOpen).is_none());

    let desktop_only: HashSet<_> = descriptors()
        .filter(|command| command.only == Some(ClientKind::Desktop))
        .map(|command| command.id)
        .collect();
    let expected_desktop_only: HashSet<_> = [
        SemanticCommandId::InviteComputer,
        SemanticCommandId::SidebarScopeChoose,
        SemanticCommandId::ServerRestart,
        SemanticCommandId::LinkAdd,
        SemanticCommandId::TranscriptFocus,
        SemanticCommandId::SettingsRowDetailsToggle,
        SemanticCommandId::SettingsRowKeyCopy,
        SemanticCommandId::DiagramExpand,
        SemanticCommandId::DiagramCopySource,
        SemanticCommandId::DiagramCopyImage,
        SemanticCommandId::DiagramSaveSvg,
        SemanticCommandId::DiagramSavePng,
        SemanticCommandId::DiagramViewerZoomIn,
        SemanticCommandId::DiagramViewerZoomOut,
        SemanticCommandId::DiagramViewerFit,
        SemanticCommandId::DiagramViewerReset,
        SemanticCommandId::DiagramViewerClose,
        SemanticCommandId::VisualOpen,
        SemanticCommandId::VisualActivate,
        SemanticCommandId::VisualRestart,
        SemanticCommandId::VisualFocus,
        SemanticCommandId::VisualFocusRelease,
        SemanticCommandId::VisualCopyDescription,
        SemanticCommandId::VisualViewerClose,
        SemanticCommandId::VisualViewSource,
        SemanticCommandId::VisualCopySource,
        SemanticCommandId::VisualCopyImage,
        SemanticCommandId::VisualSavePng,
        SemanticCommandId::NetworkMapToggle,
        SemanticCommandId::NetworkMapBack,
        SemanticCommandId::NetworkMapForward,
        SemanticCommandId::NetworkMapSearch,
        SemanticCommandId::NetworkMapZoomIn,
        SemanticCommandId::NetworkMapZoomOut,
        SemanticCommandId::NetworkMapFitAll,
        SemanticCommandId::NetworkMapResetLayout,
        SemanticCommandId::NetworkMapCentre,
        SemanticCommandId::NetworkMapFocusSelection,
        SemanticCommandId::NetworkMapShowGraph,
        SemanticCommandId::NetworkMapShowList,
    ]
    .into_iter()
    .collect();
    assert_eq!(desktop_only, expected_desktop_only);

    for (id, title) in [
        (SemanticCommandId::CommandPaletteOpen, "Command palette"),
        (
            SemanticCommandId::SidebarScopeChoose,
            "Choose sidebar scope",
        ),
        (SemanticCommandId::ServerRestart, "Restart server"),
        (SemanticCommandId::TranscriptFocus, "Focus transcript"),
        (
            SemanticCommandId::SettingsRowDetailsToggle,
            "Toggle setting details",
        ),
        (SemanticCommandId::SettingsRowKeyCopy, "Copy setting key"),
        (SemanticCommandId::QueuedPromptsOpen, "Queued prompts"),
        (
            SemanticCommandId::SettingsValuePrevious,
            "Previous setting value",
        ),
        (SemanticCommandId::SettingsValueNext, "Next setting value"),
    ] {
        assert_eq!(descriptor(id).title, title);
    }
}

#[test]
fn wsl_open_is_gated_to_windows_and_hidden_on_macos_and_linux() {
    use crate::chord::Platform;
    use crate::completion::command_matches_for_on;

    let desc = descriptor(SemanticCommandId::WslOpen);
    assert_eq!(desc.only, None);
    assert_eq!(desc.only_platform(), Some(Platform::Windows));
    assert_eq!(desc.group(), Some(CommandGroup::App));
    assert!(desc.offered_on(Platform::Windows));
    assert!(!desc.offered_on(Platform::MacOs));
    assert!(!desc.offered_on(Platform::Linux));

    assert_eq!(
        slash_command_invocation_on("/wsl", Platform::Windows),
        Some(SemanticCommandId::WslOpen)
    );
    assert_eq!(unknown_slash_command_on("/wsl", Platform::Windows), None);

    for non_windows in [Platform::MacOs, Platform::Linux] {
        assert_eq!(
            slash_command_invocation_on("/wsl", non_windows),
            None,
            "/wsl must not match on {non_windows:?}"
        );
        assert_eq!(
            unknown_slash_command_on("/wsl", non_windows),
            Some("wsl"),
            "/wsl must be treated as unknown on {non_windows:?}"
        );
        assert!(
            !listed_commands_on(non_windows).any(|cmd| cmd.id == SemanticCommandId::WslOpen),
            "listed_commands_on({non_windows:?}) must hide WslOpen"
        );
        for client in [ClientKind::Tui, ClientKind::Desktop] {
            assert!(
                !command_matches_for_on(client, non_windows, "wsl")
                    .contains(&SemanticCommandId::WslOpen),
                "slash completion for {client:?} on {non_windows:?} must hide WslOpen"
            );
        }
    }

    assert!(listed_commands_on(Platform::Windows).any(|cmd| cmd.id == SemanticCommandId::WslOpen));
    for client in [ClientKind::Tui, ClientKind::Desktop] {
        assert!(
            command_matches_for_on(client, Platform::Windows, "wsl")
                .contains(&SemanticCommandId::WslOpen),
            "slash completion for {client:?} on Windows must include WslOpen"
        );
    }
}

/// Each command's descriptor is its own entry in the catalog, and a command carrying something else than its entry's
/// stand-in finds that entry all the same.
#[test]
fn every_command_finds_its_own_descriptor() {
    for command in descriptors() {
        assert!(
            std::ptr::eq(descriptor(command.id), command),
            "{:?}",
            command.id
        );
    }
    for columns in [1, 77] {
        let id = SemanticCommandId::SidebarWidthSet { columns };
        assert_eq!(descriptor(id).id.as_str(), id.as_str());
    }
}
