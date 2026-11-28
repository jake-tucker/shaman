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

    /// Its name: the name of the scene that lays the window out for it, and how a test's message names it.
    #[cfg(any(debug_assertions, test))]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Platform::Mac => "mac",
            Platform::Windows => "windows",
            Platform::Linux => "linux",
        }
    }

    /// Whether the system's frame stays above the window, with the window's own controls in it. It does on Linux,
    /// where the band stands beneath that frame. On macOS the view runs under a transparent title bar with the traffic
    /// lights in the band, and on Windows the caption buttons sit over the band's trailing end.
    pub(crate) const fn keeps_system_frame(self) -> bool {
        matches!(self, Platform::Linux)
    }

    /// What the window's own controls take of the band at rest, outside full screen and in a left-to-right language:
    /// what Rune reports of a window on this platform, which a test on each platform holds these to. A run on one
    /// platform laying out another's window has no such window to ask, so the band keeps this room clear instead.
    pub(crate) const fn controls_at_rest(self) -> Controls {
        match self {
            // The traffic lights: the first 16 points in, three 14 points wide at a pitch of 23.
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
    ///
    /// Why the room at rest is a constant and not what a run tells Rune with `Runtime::set_chrome_insets`: a picture is
    /// taken by `--snap`, which reports the controls of the machine it runs on and gives a scene no runtime to tell
    /// otherwise, so a Mac picturing the Windows scene would keep the traffic lights' room. A test still tells Rune
    /// this platform's report with `set_chrome_insets`, and `this_platforms_controls_take_what_rune_says_they_do`
    /// holds each constant to Rune's report on its own platform.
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
