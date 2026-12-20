//! The TUI's half of the semantic commands: what one acts on when the
//! terminal names a subject for it, and the keys a terminal reaches each by.
//!
//! The commands themselves, the catalog that declares them and the reading
//! of a draft as a slash command are the model's
//! ([`shaman_client_model::commands`]); the TUI turns the model's chords into
//! a terminal's keys here, and nowhere else.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Position;
use shaman_client_model::chord::{Chord, Key, Modifiers};

use super::text_layout::CursorTarget;

use crate::protocol::{
    ApprovalId, AttachmentId, Outlook, QuestionnaireId, SessionReference, TurnId, WorkspaceId,
};

use shaman_client_model::commands::LEADER;
pub use shaman_client_model::commands::{NumericDigit, SemanticCommandId};
pub(super) use shaman_client_model::{
    commands::{
        SemanticCommandDescriptor, SemanticReach, descriptor, descriptors,
        slash_text_invocation_on, unknown_slash_command_on,
    },
    completion::{command_matches_for_on, slash_trigger},
};

/// Which Mermaid diagram a `DiagramSourceToggle` invocation targets, across
/// both the Transcript and the Issues reader.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum DiagramTarget {
    Transcript(super::transcript::TranscriptDiagramId),
    Issue(super::issues::IssueDiagramId),
}

impl From<super::transcript::TranscriptDiagramId> for DiagramTarget {
    fn from(id: super::transcript::TranscriptDiagramId) -> Self {
        Self::Transcript(id)
    }
}

impl From<super::issues::IssueDiagramId> for DiagramTarget {
    fn from(id: super::issues::IssueDiagramId) -> Self {
        Self::Issue(id)
    }
}

/// What a semantic command acts on. Most act on the view as a whole; one that
/// names a subject carries it here rather than letting the surface that
/// invoked it reach into view state itself, so a click, a keybinding, and a
/// future plugin all drive the very same command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum SemanticSubject {
    View,
    ComposerCursor(CursorTarget),
    ScreenPosition(Position),
    Hyperlink(String),
    Reference(std::sync::Arc<shaman_protocol::ComposerReference>),
    /// One Attachment, named by the thumbnail a reader pressed.
    Attachment(AttachmentId),
    /// One Mermaid diagram inside a Transcript unit or Issue body/comment,
    /// named by the toggle header a reader pressed.
    Diagram(DiagramTarget),
    /// Typed text a command carries as its own payload rather than acting
    /// on anything already in view state — the Icon Picker's search insert is
    /// the first of these.
    Text(String),
    Turn(TurnId),
    Questionnaire(QuestionnaireId),
    Approval(ApprovalId),
    Origin(Outlook),
    /// One Session, which is what a reader names by acting on its row rather
    /// than on the Session they have open.
    Session(SessionReference),
    /// One Workspace, named by the Origin it stands on and its own identity —
    /// what a Sidebar selector entry or a Workspace Picker row names it by,
    /// since neither carries a Session to name it through.
    Workspace {
        origin: Outlook,
        workspace_id: WorkspaceId,
    },
    /// One of the Client's own Server's Relays, by its address — what a
    /// Notice of it needing a login, or a Remote out of reach for want of
    /// one, names it by.
    Relay(String),
}

/// One invocation of a semantic command: which command, and what it acts on.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SemanticInvocation {
    pub(super) id: SemanticCommandId,
    pub(super) subject: SemanticSubject,
}

/// A bare command ID is an invocation against the view as a whole, which is
/// what every command that names no subject means.
impl From<SemanticCommandId> for SemanticInvocation {
    fn from(id: SemanticCommandId) -> Self {
        Self {
            id,
            subject: SemanticSubject::View,
        }
    }
}

/// A command invoked against a subject the terminal names, rather than the
/// view as a whole.
pub(super) trait InvokeOn {
    fn on_approval(self, id: ApprovalId) -> SemanticInvocation;

    fn on_questionnaire(self, id: QuestionnaireId) -> SemanticInvocation;

    /// This command invoked against one Turn, which is what a reader asks for
    /// by clicking that Turn's Fold marker.
    fn on_turn(self, turn_id: TurnId) -> SemanticInvocation;

    /// This command invoked against one Session, which is what a reader asks
    /// for from that Session's own row in the Sidebar.
    fn on_session(self, session: SessionReference) -> SemanticInvocation;

    /// This command invoked against one Workspace, which is what a Sidebar
    /// selector entry's or a Workspace Picker row's own context menu names it
    /// by.
    fn on_workspace(self, origin: Outlook, workspace_id: WorkspaceId) -> SemanticInvocation;

    /// This command invoked against one Origin, which is what an unreachable
    /// Remote row names when the reader retries it.
    fn on_origin(self, outlook: Outlook) -> SemanticInvocation;

    /// This command invoked against one of the Client's own Server's Relays,
    /// which is what a Notice of it, or a Remote out of reach for want of a
    /// login there, names.
    fn on_relay(self, address: String) -> SemanticInvocation;

    /// This command invoked against one Attachment, which is what a reader
    /// names by pressing its thumbnail.
    fn on_attachment(self, attachment_id: AttachmentId) -> SemanticInvocation;

    /// This command invoked against one Mermaid diagram in the Transcript or
    /// the Issues reader.
    fn on_diagram(self, diagram: impl Into<DiagramTarget>) -> SemanticInvocation;

    fn on_hyperlink(self, target: String) -> SemanticInvocation;

    /// This command invoked with typed text as its own payload, which is what
    /// the Icon Picker's search insert carries in place of a target.
    fn on_text(self, text: String) -> SemanticInvocation;
}

impl InvokeOn for SemanticCommandId {
    fn on_approval(self, id: ApprovalId) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Approval(id),
        }
    }

    fn on_questionnaire(self, id: QuestionnaireId) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Questionnaire(id),
        }
    }

    fn on_turn(self, turn_id: TurnId) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Turn(turn_id),
        }
    }

    fn on_session(self, session: SessionReference) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Session(session),
        }
    }

    fn on_workspace(self, origin: Outlook, workspace_id: WorkspaceId) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Workspace {
                origin,
                workspace_id,
            },
        }
    }

    fn on_origin(self, outlook: Outlook) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Origin(outlook),
        }
    }

    fn on_relay(self, address: String) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Relay(address),
        }
    }

    fn on_attachment(self, attachment_id: AttachmentId) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Attachment(attachment_id),
        }
    }

    fn on_diagram(self, diagram: impl Into<DiagramTarget>) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Diagram(diagram.into()),
        }
    }

    fn on_hyperlink(self, target: String) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Hyperlink(target),
        }
    }

    fn on_text(self, text: String) -> SemanticInvocation {
        SemanticInvocation {
            id: self,
            subject: SemanticSubject::Text(text),
        }
    }
}

/// The command a key pressed after the Leader reaches.
pub(super) fn command_for_leader_key(key: KeyEvent) -> Option<SemanticCommandId> {
    command_for_terminal_key(key, true)
}

/// The command a key pressed alone reaches from the composer.
pub(super) fn command_for_direct_semantic_key(key: KeyEvent) -> Option<SemanticCommandId> {
    command_for_terminal_key(key, false)
}

fn command_for_terminal_key(key: KeyEvent, after_leader: bool) -> Option<SemanticCommandId> {
    let pressed = as_reported(key);
    descriptors().find_map(|command| {
        command
            .terminal
            .filter(|binding| {
                binding.after_leader == after_leader && terminal_key(binding.chord) == pressed
            })
            .map(|_| command.id)
    })
}

/// Accept either desktop chord when forwarded by a terminal. Shifted
/// letters arrive as a capital, a lowercase letter with Shift, or both.
pub(super) fn is_palette_key(key: KeyEvent) -> bool {
    use shaman_client_model::chord::Platform;
    let Some(binding) = descriptor(SemanticCommandId::CommandPaletteOpen).window else {
        return false;
    };
    let (code, modifiers) = as_reported(key);
    let code = match code {
        KeyCode::Char(ch) if modifiers.contains(KeyModifiers::SHIFT) => {
            KeyCode::Char(ch.to_ascii_uppercase())
        }
        _ => code,
    };
    [Platform::MacOs, Platform::Windows, Platform::Linux]
        .into_iter()
        .any(|platform| binding.on(platform).map(terminal_key) == Some((code, modifiers)))
}

/// Whether `key` begins a Leader sequence: the model's [`LEADER`], as a
/// terminal sends it.
pub(super) fn is_leader(key: KeyEvent) -> bool {
    as_reported(key) == terminal_key(LEADER)
}

/// `key` in the one form [`terminal_key`] gives a chord: a terminal sends
/// Shift+Tab as BackTab with Shift or without, and a capital letter with
/// Shift or without, so both hold Shift here.
fn as_reported(key: KeyEvent) -> (KeyCode, KeyModifiers) {
    match key.code {
        KeyCode::BackTab => (KeyCode::BackTab, key.modifiers | KeyModifiers::SHIFT),
        KeyCode::Char(character) if character.is_uppercase() => {
            (key.code, key.modifiers | KeyModifiers::SHIFT)
        }
        code => (code, key.modifiers),
    }
}

/// The terminal's key for the model's `chord`, as a terminal reports it. A
/// terminal has no ⌘, so the primary modifier is Ctrl here; Shift with a
/// letter sends the capital, and Shift with Tab sends BackTab, each still
/// holding Shift.
pub(super) fn terminal_key(chord: Chord) -> (KeyCode, KeyModifiers) {
    let shifted = chord.modifiers.contains(Modifiers::SHIFT);
    let code = match chord.key {
        Key::Char(character) if shifted && character.is_lowercase() => {
            let mut capitals = character.to_uppercase();
            match (capitals.next(), capitals.next()) {
                (Some(capital), None) => KeyCode::Char(capital),
                _ => KeyCode::Char(character),
            }
        }
        Key::Char(character) => KeyCode::Char(character),
        Key::Enter => KeyCode::Enter,
        Key::Esc => KeyCode::Esc,
        Key::Tab if shifted => KeyCode::BackTab,
        Key::Tab => KeyCode::Tab,
        Key::Backspace => KeyCode::Backspace,
        Key::Delete => KeyCode::Delete,
        Key::Up => KeyCode::Up,
        Key::Down => KeyCode::Down,
        Key::Left => KeyCode::Left,
        Key::Right => KeyCode::Right,
        Key::Home => KeyCode::Home,
        Key::End => KeyCode::End,
        Key::PageUp => KeyCode::PageUp,
        Key::PageDown => KeyCode::PageDown,
        Key::F(number) => KeyCode::F(number),
    };
    (code, terminal_modifiers(chord.modifiers))
}

/// The terminal's modifiers for the model's, the primary modifier held as
/// Ctrl.
pub(super) fn terminal_modifiers(modifiers: Modifiers) -> KeyModifiers {
    [
        (Modifiers::CONTROL, KeyModifiers::CONTROL),
        (Modifiers::PRIMARY, KeyModifiers::CONTROL),
        (Modifiers::SHIFT, KeyModifiers::SHIFT),
        (Modifiers::ALT, KeyModifiers::ALT),
        (Modifiers::COMMAND, KeyModifiers::SUPER),
    ]
    .into_iter()
    .filter(|(model, _)| modifiers.contains(*model))
    .fold(KeyModifiers::NONE, |held, (_, terminal)| held | terminal)
}

/// The model's modifiers for a terminal's: Ctrl, Shift and Alt as they are,
/// and Super as ⌘. Hyper and Meta, which the model has no word for, are
/// left out.
pub(super) fn model_modifiers(modifiers: KeyModifiers) -> Modifiers {
    [
        (KeyModifiers::CONTROL, Modifiers::CONTROL),
        (KeyModifiers::SHIFT, Modifiers::SHIFT),
        (KeyModifiers::ALT, Modifiers::ALT),
        (KeyModifiers::SUPER, Modifiers::COMMAND),
    ]
    .into_iter()
    .filter(|(terminal, _)| modifiers.contains(*terminal))
    .fold(Modifiers::NONE, |held, (_, model)| held | model)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key the TUI has always reached a command by, written in the
    /// terminal's own type: whether it follows the Leader, the key, and the
    /// modifiers held with it.
    const TERMINAL_KEYS: [(SemanticCommandId, bool, char, KeyModifiers); 22] = [
        (
            SemanticCommandId::CommandPaletteOpen,
            true,
            '/',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::ApprovalPostureCycle,
            false,
            'g',
            KeyModifiers::CONTROL,
        ),
        (
            SemanticCommandId::ApprovalPostureOpen,
            true,
            'p',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::ApprovalOpen,
            false,
            'y',
            KeyModifiers::CONTROL,
        ),
        (
            SemanticCommandId::QuestionnaireOpen,
            false,
            'q',
            KeyModifiers::CONTROL,
        ),
        (SemanticCommandId::ThemeList, true, 't', KeyModifiers::NONE),
        (SemanticCommandId::ModelList, true, 'm', KeyModifiers::NONE),
        (
            SemanticCommandId::ModelOptions,
            true,
            'o',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::ModelOptionReasoningCycle,
            false,
            't',
            KeyModifiers::CONTROL,
        ),
        (
            SemanticCommandId::SessionList,
            true,
            'l',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::WorkspaceList,
            true,
            'w',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::WorkspaceBrowse,
            true,
            'b',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::TranscriptFoldsToggle,
            true,
            'f',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::TranscriptGroupsToggle,
            true,
            'g',
            KeyModifiers::NONE,
        ),
        (SemanticCommandId::SessionNew, true, 'n', KeyModifiers::NONE),
        (
            SemanticCommandId::SidebarToggle,
            false,
            'b',
            KeyModifiers::CONTROL,
        ),
        (
            SemanticCommandId::ComposerClipboardPaste,
            false,
            'v',
            KeyModifiers::CONTROL,
        ),
        (
            SemanticCommandId::ComposerPasteExpand,
            true,
            'e',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::AsideToggle,
            true,
            'a',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::RemoteRetry,
            true,
            'r',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::SettingsOpen,
            true,
            ',',
            KeyModifiers::NONE,
        ),
        (
            SemanticCommandId::QueuedPromptsOpen,
            true,
            'q',
            KeyModifiers::NONE,
        ),
    ];

    fn command_for(after_leader: bool, key: KeyEvent) -> Option<SemanticCommandId> {
        if after_leader {
            command_for_leader_key(key)
        } else {
            command_for_direct_semantic_key(key)
        }
    }

    #[test]
    fn every_terminal_key_reaches_the_command_it_always_has() {
        for (id, after_leader, character, modifiers) in TERMINAL_KEYS {
            let key = KeyEvent::new(KeyCode::Char(character), modifiers);
            assert_eq!(command_for(after_leader, key), Some(id), "{key:?}");
            // The same key on the other side of the Leader is not this
            // command.
            assert_ne!(command_for(!after_leader, key), Some(id), "{key:?}");
        }
    }

    #[test]
    fn a_key_the_catalog_binds_to_nothing_reaches_nothing() {
        for key in [
            KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL),
            KeyEvent::new(KeyCode::Char('b'), KeyModifiers::ALT),
            KeyEvent::new(
                KeyCode::Char('b'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            ),
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL),
        ] {
            assert_eq!(command_for_direct_semantic_key(key), None, "{key:?}");
            assert_eq!(command_for_leader_key(key), None, "{key:?}");
        }
    }

    #[test]
    fn the_models_chord_is_the_terminals_key() {
        assert_eq!(
            terminal_key(Chord::ctrl('b')),
            (KeyCode::Char('b'), KeyModifiers::CONTROL)
        );
        assert_eq!(
            terminal_key(Chord::new(Key::PageUp, Modifiers::NONE)),
            (KeyCode::PageUp, KeyModifiers::NONE)
        );
        assert_eq!(
            terminal_key(Chord::new(Key::F(6), Modifiers::SHIFT)),
            (KeyCode::F(6), KeyModifiers::SHIFT)
        );
        // A terminal has no ⌘, so the primary modifier is Ctrl there.
        assert_eq!(
            terminal_key(Chord::primary('b')),
            (KeyCode::Char('b'), KeyModifiers::CONTROL)
        );
    }

    #[test]
    fn a_shifted_chord_is_the_key_a_terminal_sends_for_it() {
        // Shift with a letter sends its capital, and Shift with Tab sends
        // BackTab, each still holding Shift.
        assert_eq!(
            terminal_key(Chord::plain('b').with(Modifiers::SHIFT)),
            (KeyCode::Char('B'), KeyModifiers::SHIFT)
        );
        assert_eq!(
            terminal_key(Chord::primary('b').with(Modifiers::SHIFT)),
            (
                KeyCode::Char('B'),
                KeyModifiers::CONTROL | KeyModifiers::SHIFT
            )
        );
        assert_eq!(
            terminal_key(Chord::new(Key::Tab, Modifiers::SHIFT)),
            (KeyCode::BackTab, KeyModifiers::SHIFT)
        );
        assert_eq!(
            terminal_key(Chord::new(Key::Char(','), Modifiers::SHIFT)),
            (KeyCode::Char(','), KeyModifiers::SHIFT),
            "a mark has no capital"
        );
        // Either way a terminal sends them, they are the same key.
        for sent in [
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
        ] {
            assert_eq!(
                as_reported(sent),
                terminal_key(Chord::new(Key::Tab, Modifiers::SHIFT))
            );
        }
        for sent in [
            KeyEvent::new(KeyCode::Char('B'), KeyModifiers::NONE),
            KeyEvent::new(KeyCode::Char('B'), KeyModifiers::SHIFT),
        ] {
            assert_eq!(
                as_reported(sent),
                terminal_key(Chord::plain('b').with(Modifiers::SHIFT))
            );
        }
    }

    #[test]
    fn the_leader_is_ctrl_x_as_a_terminal_sends_it() {
        assert!(is_leader(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::CONTROL
        )));
        assert!(!is_leader(KeyEvent::new(
            KeyCode::Char('x'),
            KeyModifiers::NONE
        )));
        assert!(!is_leader(KeyEvent::new(
            KeyCode::Char('X'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        )));
    }

    #[test]
    fn a_clicks_modifiers_cross_into_the_model_and_back_unchanged() {
        for held in [
            KeyModifiers::NONE,
            KeyModifiers::CONTROL,
            KeyModifiers::SHIFT,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT | KeyModifiers::ALT,
        ] {
            assert_eq!(terminal_modifiers(model_modifiers(held)), held);
        }
        assert_eq!(
            model_modifiers(KeyModifiers::SHIFT | KeyModifiers::HYPER),
            Modifiers::SHIFT
        );
    }
}
