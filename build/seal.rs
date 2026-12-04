//! The updater's compile-time seal (ADR-0099), decided from what a build is stamped with. `build.rs` compiles a build
//! by it, and the library's tests hold it to its rules, since a build script has no tests of its own.

/// What a build is stamped with, as the seal reads it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stamp<'a> {
    /// `SHAMAN_RELEASE_TRACK`, which CI's release builds alone are stamped with; empty, as a workflow passing an unset
    /// expression sets it, it stamps nothing.
    pub(crate) release_track: Option<&'a str>,
    /// Whether the `updater-test-override` feature is asked for.
    pub(crate) override_asked: bool,
    /// The target triple the build is for.
    pub(crate) target: &'a str,
    /// `SHAMAN_APPLE_TEAM_ID`, the Developer ID Team a macOS build holds an update's code signature to.
    pub(crate) apple_team_id: Option<&'a str>,
}

/// How the seal compiles a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Seal {
    /// An official release, `cfg(shaman_release_build)`.
    pub(crate) release_build: bool,
    /// The updater's test override compiled in, `cfg(shaman_updater_test_override)`.
    pub(crate) test_override: bool,
}

/// The seal of a build stamped `stamp`, or why it is refused. A release build compiles the test override out, and
/// every other build compiles it in: a local build, which updates itself from nothing, and one asking for it, for a
/// dry run against a release served locally. Refused are a release build asking for the override, which could
/// redirect what it follows, and a macOS release build with no Developer ID Team, which would skip the code-signature
/// check of every update it installs.
pub(crate) fn seal(stamp: Stamp<'_>) -> Result<Seal, String> {
    let release_build = stamp
        .release_track
        .is_some_and(|track| !track.trim().is_empty());
    if release_build && stamp.override_asked {
        return Err(
            "a build stamped SHAMAN_RELEASE_TRACK must not compile in the updater's test override; build the dry \
             run without SHAMAN_RELEASE_TRACK or without --features updater-test-override"
                .to_owned(),
        );
    }
    if release_build
        && stamp.target.contains("apple-darwin")
        && stamp
            .apple_team_id
            .is_none_or(|team| team.trim().is_empty())
    {
        return Err(format!(
            "a build stamped SHAMAN_RELEASE_TRACK for {} must name the Developer ID Team updates are signed by in \
             SHAMAN_APPLE_TEAM_ID, or it would install updates it never checked the signature of",
            stamp.target
        ));
    }
    Ok(Seal {
        release_build,
        test_override: !release_build || stamp.override_asked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAC: &str = "aarch64-apple-darwin";
    const LINUX: &str = "x86_64-unknown-linux-gnu";
    const WINDOWS: &str = "x86_64-pc-windows-msvc";

    fn stamp(
        release_track: Option<&'static str>,
        override_asked: bool,
        target: &'static str,
    ) -> Stamp<'static> {
        Stamp {
            release_track,
            override_asked,
            target,
            apple_team_id: Some("ABCDE12345"),
        }
    }

    #[test]
    fn a_local_build_compiles_the_override_in_and_is_no_release() {
        for target in [MAC, LINUX, WINDOWS] {
            for override_asked in [false, true] {
                assert_eq!(
                    seal(Stamp {
                        apple_team_id: None,
                        ..stamp(None, override_asked, target)
                    }),
                    Ok(Seal {
                        release_build: false,
                        test_override: true,
                    }),
                    "{target}: a build CI does not stamp needs no Team"
                );
            }
        }
    }

    #[test]
    fn a_release_build_compiles_the_override_out() {
        for target in [MAC, LINUX, WINDOWS] {
            assert_eq!(
                seal(stamp(Some("stable"), false, target)),
                Ok(Seal {
                    release_build: true,
                    test_override: false,
                }),
                "{target}"
            );
        }
    }

    #[test]
    fn a_release_build_asking_for_the_override_is_refused() {
        for target in [MAC, LINUX, WINDOWS] {
            assert!(
                seal(stamp(Some("stable"), true, target)).is_err(),
                "{target}"
            );
        }
    }

    #[test]
    fn a_macos_release_build_naming_no_team_is_refused_and_others_need_none() {
        for team in [None, Some(""), Some("  ")] {
            let refused = seal(Stamp {
                apple_team_id: team,
                ..stamp(Some("stable"), false, MAC)
            })
            .unwrap_err();
            assert!(refused.contains("SHAMAN_APPLE_TEAM_ID"), "{refused}");
            assert!(
                seal(Stamp {
                    apple_team_id: team,
                    ..stamp(Some("stable"), false, "x86_64-apple-darwin")
                })
                .is_err()
            );
        }
        for target in [LINUX, WINDOWS] {
            assert!(
                seal(Stamp {
                    apple_team_id: None,
                    ..stamp(Some("stable"), false, target)
                })
                .is_ok(),
                "{target}"
            );
        }
    }

    #[test]
    fn an_empty_track_stamps_no_release() {
        for track in ["", "  "] {
            for target in [MAC, LINUX, WINDOWS] {
                assert_eq!(
                    seal(Stamp {
                        apple_team_id: None,
                        ..stamp(Some(track), true, target)
                    }),
                    Ok(Seal {
                        release_build: false,
                        test_override: true,
                    }),
                    "{track:?} for {target}"
                );
            }
        }
    }
}
