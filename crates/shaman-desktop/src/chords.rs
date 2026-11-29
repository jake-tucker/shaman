//! The chords a window reaches Semantic Commands by. The model's command catalog declares each command's window chord
//! beside its terminal binding (`SemanticCommandDescriptor::window`), so the catalog is the one table of them: the
//! window turns each into Rune's chord and lets Rune match the keys pressed against it, as Rune matches any chord on
//! each platform's keyboard. What a command matched does is the window's ([`Window::run_command`]); a command the
//! window cannot carry out yet takes no key, which goes on to whatever else takes it.

use rune::{ChordKey, ChordMod, KeyEvent};
use shaman_client_model::chord::{self, Chord, Key, Modifiers};
use shaman_client_model::commands::{SemanticCommandId, window_chords};
use shaman_client_model::destination::DestinationPurpose;
use shaman_client_model::directory_browser::DirectoryBrowserProvenance;

use crate::platform::Platform;
use crate::window::Window;

/// The platform the catalog resolves a chord for.
fn chord_platform(platform: Platform) -> chord::Platform {
    match platform {
        Platform::Mac => chord::Platform::MacOs,
        Platform::Windows => chord::Platform::Windows,
        Platform::Linux => chord::Platform::Linux,
    }
}

/// The catalog's `chord` as Rune writes it.
fn rune_chord(chord: Chord) -> rune::Chord {
    let key = match chord.key {
        Key::Char(character) => ChordKey::Char(character),
        Key::Enter => ChordKey::Enter,
        Key::Esc => ChordKey::Escape,
        Key::Tab => ChordKey::Tab,
        Key::Backspace => ChordKey::Backspace,
        Key::Delete => ChordKey::Delete,
        Key::Up => ChordKey::Up,
        Key::Down => ChordKey::Down,
        Key::Left => ChordKey::Left,
        Key::Right => ChordKey::Right,
        Key::Home => ChordKey::Home,
        Key::End => ChordKey::End,
        Key::PageUp => ChordKey::PageUp,
        Key::PageDown => ChordKey::PageDown,
        Key::F(number) => ChordKey::Function(number),
    };
    [
        (Modifiers::PRIMARY, ChordMod::Primary),
        (Modifiers::CONTROL, ChordMod::Ctrl),
        (Modifiers::ALT, ChordMod::Alt),
        (Modifiers::SHIFT, ChordMod::Shift),
        (Modifiers::COMMAND, ChordMod::Super),
    ]
    .into_iter()
    .filter(|(held, _)| chord.modifiers.contains(*held))
    .fold(rune::Chord::new(key), |rune, (_, modifier)| {
        rune.with(modifier)
    })
}

/// The command `ev` presses on `platform`, as the catalog declares its window chord, where it presses one.
pub(crate) fn pressed(platform: Platform, ev: &KeyEvent) -> Option<SemanticCommandId> {
    let keys = crate::composer::keys_of(platform);
    window_chords(chord_platform(platform))
        .find(|(_, chord)| rune_chord(*chord).matches_on(ev, keys))
        .map(|(id, _)| id)
}

impl Window {
    /// Carries out the command `id`, which a chord pressed: answers whether the window carries it out, which a command
    /// of a surface not yet drawn here it does not.
    pub(crate) fn run_command(&mut self, id: SemanticCommandId) -> bool {
        match id {
            SemanticCommandId::SessionNew => {
                self.new_session();
                true
            }
            SemanticCommandId::ApprovalOpen => self.open_or_cycle_intervention(),
            SemanticCommandId::WorkspaceList => {
                self.open_workspace_picker();
                true
            }
            SemanticCommandId::WorkspaceBrowse => {
                self.open_directory_browser(DirectoryBrowserProvenance::Standalone(
                    DestinationPurpose::Landing,
                ));
                true
            }
            SemanticCommandId::WorktreeList => {
                self.open_worktree_picker();
                true
            }
            SemanticCommandId::SessionSidekick => {
                self.open_sidekick();
                true
            }
            SemanticCommandId::QueuedPromptsOpen => {
                self.open_queued_prompts();
                true
            }
            SemanticCommandId::ServerRestart => {
                self.open_restart_dialog();
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use rune::Mods;

    use super::*;

    fn held(platform: Platform) -> Mods {
        match platform {
            Platform::Mac => Mods {
                cmd: true,
                ..Mods::default()
            },
            Platform::Windows | Platform::Linux => Mods {
                ctrl: true,
                ..Mods::default()
            },
        }
    }

    #[test]
    fn the_catalogs_window_chords_match_each_platforms_primary_modifier() {
        for platform in Platform::ALL {
            for (ch, expected) in [
                ('n', SemanticCommandId::SessionNew),
                ('o', SemanticCommandId::WorkspaceList),
            ] {
                let ev = KeyEvent {
                    key: rune::Key::Command(ch),
                    mods: held(platform),
                };
                assert_eq!(pressed(platform, &ev), Some(expected), "{platform:?}: {ch}");
                let bare = KeyEvent {
                    key: rune::Key::Text(ch.to_string()),
                    mods: Mods::default(),
                };
                assert_eq!(pressed(platform, &bare), None, "{platform:?}: {ch} alone");
            }
        }
    }

    #[test]
    fn the_catalogs_chord_for_intervention_is_pressed_by_each_platforms_primary_modifier_and_i() {
        for platform in Platform::ALL {
            let ev = KeyEvent {
                key: rune::Key::Command('i'),
                mods: held(platform),
            };
            assert_eq!(
                pressed(platform, &ev),
                Some(SemanticCommandId::ApprovalOpen),
                "{platform:?}"
            );
            let bare = KeyEvent {
                key: rune::Key::Text("i".to_owned()),
                mods: Mods::default(),
            };
            assert_eq!(pressed(platform, &bare), None, "{platform:?}: i alone");
        }
    }
}
