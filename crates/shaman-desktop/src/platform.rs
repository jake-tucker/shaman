//! Which platform's window the view lays out for.
//!
//! The platform is a value the view reads, not a `cfg`: it is taken from the build by default and set by a test or a
//! scene, so every machine draws, tests and pictures all three layouts. `cfg` is kept for where an OS is called.

/// The three platforms Shaman runs on, as a window's layout tells them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Platform {
    Mac,
    Windows,
    Linux,
}

impl Platform {
    #[cfg(test)]
    pub(crate) const ALL: [Platform; 3] = [Platform::Mac, Platform::Windows, Platform::Linux];

    /// The platform this build runs on. Every Unix but macOS lays out as Linux does.
    pub(crate) const fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }

    /// Its name in a scene's name and a test's message.
    #[cfg(test)]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Platform::Mac => "mac",
            Platform::Windows => "windows",
            Platform::Linux => "linux",
        }
    }

    /// Whether the app draws the band its window's controls sit over. On macOS the view runs under a transparent title
    /// bar with the traffic lights in the band, and on Windows the caption buttons sit over its trailing end. On Linux
    /// the system's frame stays above the window and the band is a plain toolbar beneath it.
    pub(crate) const fn draws_title_bar(self) -> bool {
        matches!(self, Platform::Mac | Platform::Windows)
    }

    /// What the window's own controls take of the band at rest, outside full screen and in a left-to-right language:
    /// what Rune reports of a window on this platform, which a test on each platform holds these to. A run on one
    /// platform laying out another's window has no such window to ask, so the band keeps this room clear instead.
    pub(crate) const fn controls_at_rest(self) -> Controls {
        match self {
            // The traffic lights from 16 points in, three of 12 with 8 between, and 8 after them.
            Platform::Mac => Controls {
                leading: 76.0,
                trailing: 0.0,
            },
            // Three caption buttons of 46 points.
            Platform::Windows => Controls {
                leading: 0.0,
                trailing: 138.0,
            },
            Platform::Linux => Controls {
                leading: 0.0,
                trailing: 0.0,
            },
        }
    }
}

/// The room, in points, the band keeps clear at each end for the window's own controls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Controls {
    pub(crate) leading: f32,
    pub(crate) trailing: f32,
}

impl Controls {
    /// The room the controls take in a window laid out for `platform`, given what Rune reports of the window this run
    /// has. Where the run's own platform is the one laid out for, Rune's report is the truth, full screen and a
    /// right-to-left language included; otherwise the run has no window of that platform and the band keeps its room
    /// at rest.
    pub(crate) fn of(platform: Platform, reported: rune::ChromeInsets) -> Controls {
        if platform == Platform::current() {
            Controls {
                leading: reported.leading,
                trailing: reported.trailing,
            }
        } else {
            platform.controls_at_rest()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_platform_not_this_one_keeps_its_controls_room_at_rest() {
        let mut reported = rune::ChromeInsets::default();
        reported.leading = 5.0;
        reported.trailing = 7.0;
        for platform in Platform::ALL {
            let expected = if platform == Platform::current() {
                Controls {
                    leading: 5.0,
                    trailing: 7.0,
                }
            } else {
                platform.controls_at_rest()
            };
            assert_eq!(
                Controls::of(platform, reported),
                expected,
                "{}",
                platform.name()
            );
        }
    }
}
