//! A key pressed with its modifiers, in the model's own words, so the command
//! catalog can say which key reaches a command without naming any Client's
//! key type. Each Client turns a [`Chord`] into its own: the TUI into a
//! terminal's key event, a window into its toolkit's.
//!
//! A chord a window presses is written against the primary modifier, which is
//! ⌘ on a Mac and Ctrl elsewhere, so one declaration says the same letter on
//! every platform; a platform where that chord will not do declares its own
//! in its place ([`WindowChord`]). A terminal has no ⌘, so what it is bound to
//! is written with Ctrl itself.

/// The key a chord is pressed on, short of its modifiers.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Key {
    /// A key that types a character: a letter, a digit, or a mark such as `,`.
    /// A letter is written in lower case, whatever Shift does to it.
    Char(char),
    Enter,
    Esc,
    Tab,
    Backspace,
    Delete,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// A function key, by its number: `F(6)` is F6.
    F(u8),
}

/// The modifiers held with a key, as a set.
///
/// [`Modifiers::PRIMARY`] is not a key of its own: it stands in a declaration
/// for whichever of ⌘ and Ctrl the platform presses commands with, and
/// [`Chord::on`] resolves it to one of them. A chord a Client is handed for a
/// key actually pressed never holds it.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Modifiers(u8);

impl Modifiers {
    pub const NONE: Self = Self(0);
    pub const CONTROL: Self = Self(1);
    pub const SHIFT: Self = Self(1 << 1);
    /// Alt, which a Mac calls Option (⌥).
    pub const ALT: Self = Self(1 << 2);
    /// ⌘ on a Mac; the Windows key, or Super, elsewhere.
    pub const COMMAND: Self = Self(1 << 3);
    /// ⌘ on a Mac and Ctrl elsewhere, in a chord declared for a window.
    pub const PRIMARY: Self = Self(1 << 4);

    /// The modifiers in either set.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The modifiers in this set and not in `other`.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Whether every modifier in `other` is in this set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

/// A key and the modifiers held with it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Chord {
    pub key: Key,
    pub modifiers: Modifiers,
}

impl Chord {
    pub const fn new(key: Key, modifiers: Modifiers) -> Self {
        Self { key, modifiers }
    }

    /// `character`'s key with nothing held.
    pub const fn plain(character: char) -> Self {
        Self::new(Key::Char(character), Modifiers::NONE)
    }

    /// `character`'s key with Ctrl held.
    pub const fn ctrl(character: char) -> Self {
        Self::new(Key::Char(character), Modifiers::CONTROL)
    }

    /// `character`'s key with the primary modifier held: ⌘ on a Mac, Ctrl
    /// elsewhere.
    pub const fn primary(character: char) -> Self {
        Self::new(Key::Char(character), Modifiers::PRIMARY)
    }

    /// This chord with `modifiers` held as well.
    #[must_use]
    pub const fn with(self, modifiers: Modifiers) -> Self {
        Self::new(self.key, self.modifiers.union(modifiers))
    }

    /// The chord as `platform` presses it: the primary modifier held as ⌘ on
    /// a Mac and as Ctrl elsewhere, and every other modifier as it is.
    #[must_use]
    pub const fn on(self, platform: Platform) -> Self {
        if !self.modifiers.contains(Modifiers::PRIMARY) {
            return self;
        }
        let pressed = match platform {
            Platform::MacOs => Modifiers::COMMAND,
            Platform::Windows | Platform::Linux => Modifiers::CONTROL,
        };
        Self::new(
            self.key,
            self.modifiers.without(Modifiers::PRIMARY).union(pressed),
        )
    }
}

/// A platform a window runs on, which decides what the primary modifier is
/// and whose override of a chord holds.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
}

impl Platform {
    /// The platform this build is running on.
    pub const fn current() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::MacOs
        }
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            Self::Linux
        }
    }
}

/// The chord a window presses a command by: one written against the primary
/// modifier for every platform, with an override in its place where a
/// platform needs another chord, or none.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WindowChord {
    chord: Option<Chord>,
    overrides: &'static [(Platform, Option<Chord>)],
}

impl WindowChord {
    /// `chord` on every platform.
    pub const fn everywhere(chord: Chord) -> Self {
        Self {
            chord: Some(chord),
            overrides: &[],
        }
    }

    /// No chord but where an override gives one.
    pub const fn nowhere() -> Self {
        Self {
            chord: None,
            overrides: &[],
        }
    }

    /// This chord, with each platform `overrides` names pressing the chord it
    /// gives there, or none.
    #[must_use]
    pub const fn except(self, overrides: &'static [(Platform, Option<Chord>)]) -> Self {
        Self {
            chord: self.chord,
            overrides,
        }
    }

    /// The chord `platform` presses, with its primary modifier resolved, or
    /// none where the platform has none.
    pub fn on(&self, platform: Platform) -> Option<Chord> {
        self.overrides
            .iter()
            .find(|(overridden, _)| *overridden == platform)
            .map_or(self.chord, |(_, chord)| *chord)
            .map(|chord| chord.on(platform))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_PLATFORMS: [Platform; 3] = [Platform::MacOs, Platform::Windows, Platform::Linux];

    #[test]
    fn the_primary_modifier_is_command_on_a_mac_and_control_elsewhere() {
        let chord = Chord::primary('b').with(Modifiers::SHIFT);

        assert_eq!(
            chord.on(Platform::MacOs),
            Chord::new(Key::Char('b'), Modifiers::COMMAND | Modifiers::SHIFT)
        );
        for platform in [Platform::Windows, Platform::Linux] {
            assert_eq!(
                chord.on(platform),
                Chord::new(Key::Char('b'), Modifiers::CONTROL | Modifiers::SHIFT)
            );
        }
    }

    #[test]
    fn a_chord_without_the_primary_modifier_is_pressed_as_written_everywhere() {
        let chord = Chord::ctrl('n');

        for platform in ALL_PLATFORMS {
            assert_eq!(chord.on(platform), chord);
        }
    }

    #[test]
    fn a_window_chord_holds_everywhere_but_where_a_platform_overrides_it() {
        const FOLLOW_LATEST: WindowChord =
            WindowChord::everywhere(Chord::new(Key::End, Modifiers::PRIMARY)).except(&[(
                Platform::MacOs,
                Some(Chord::new(Key::Down, Modifiers::PRIMARY)),
            )]);

        assert_eq!(
            FOLLOW_LATEST.on(Platform::MacOs),
            Some(Chord::new(Key::Down, Modifiers::COMMAND))
        );
        assert_eq!(
            FOLLOW_LATEST.on(Platform::Windows),
            Some(Chord::new(Key::End, Modifiers::CONTROL))
        );
        assert_eq!(
            FOLLOW_LATEST.on(Platform::Linux),
            Some(Chord::new(Key::End, Modifiers::CONTROL))
        );
    }

    #[test]
    fn an_override_may_take_a_chord_away_or_give_one_where_there_is_none() {
        const SETTINGS: WindowChord =
            WindowChord::everywhere(Chord::primary(',')).except(&[(Platform::Linux, None)]);
        const QUIT: WindowChord =
            WindowChord::nowhere().except(&[(Platform::MacOs, Some(Chord::primary('q')))]);

        assert_eq!(
            SETTINGS.on(Platform::MacOs),
            Some(Chord::new(Key::Char(','), Modifiers::COMMAND))
        );
        assert_eq!(SETTINGS.on(Platform::Linux), None);
        assert_eq!(
            QUIT.on(Platform::MacOs),
            Some(Chord::new(Key::Char('q'), Modifiers::COMMAND))
        );
        assert_eq!(QUIT.on(Platform::Windows), None);
        assert_eq!(QUIT.on(Platform::Linux), None);
    }

    #[test]
    fn modifiers_combine_as_a_set() {
        let held = Modifiers::CONTROL | Modifiers::SHIFT;

        assert!(held.contains(Modifiers::CONTROL));
        assert!(held.contains(Modifiers::SHIFT));
        assert!(!held.contains(Modifiers::ALT));
        assert_eq!(held.without(Modifiers::CONTROL), Modifiers::SHIFT);
        assert!(Modifiers::NONE.is_empty());
        assert!(!held.is_empty());
    }
}
