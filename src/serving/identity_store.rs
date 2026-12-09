//! Which store a Server keeps a new identity key in (ADRs 0050 and 0096):
//! hardware first on a release build, a file on a debug build or one Cargo
//! runs, or the one store `SHAMAN_IDENTITY_STORE` names. The stores
//! themselves are [`crate::secret_store`]'s, under
//! [`crate::secret_store::SecretNamespace::ServerIdentity`].

use crate::runtime::IdentityStoreChoice;

/// Which store a Server keeps a new identity key in, by what chose it, and
/// whether a key kept in the file is moved into the platform credential
/// store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// A release build, which keeps it in hardware where it can, and
    /// otherwise only in the software its machine's identity policy allows
    /// (ADR-0096).
    ReleaseBuild,
    /// A debug build, which keeps it in the file: every build is a program
    /// the platform credential store has never seen, and would ask its user
    /// about.
    DebugBuild,
    /// A release build Cargo runs — by `cargo run`, `cargo test` or `cargo
    /// nextest run` — which keeps it in the file as a debug build does: it
    /// too is a program the platform credential store has never seen, and a
    /// test's Server keeps nothing in the store of the machine it runs on.
    CargoRun,
    /// `SHAMAN_IDENTITY_STORE`, naming the one store whatever the build,
    /// and whether the build it chose for ships, as a release build Cargo
    /// does not run.
    Chosen {
        store: IdentityStoreChoice,
        shipped: bool,
    },
}

/// Where a [`Selection`] keeps a new identity key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Creation {
    /// In this store alone: where it cannot keep the key, none is made.
    Only(IdentityStoreChoice),
    /// In hardware, and otherwise only in the software the machine's
    /// identity policy allows: never silently in software.
    HardwareFirst,
}

/// Whether this build is a release build as it ships: neither a debug
/// build nor one Cargo runs, each of which keeps its key in a file and warns
/// of nothing.
pub(crate) fn this_build_ships() -> bool {
    !cfg!(debug_assertions) && std::env::var_os("CARGO_MANIFEST_DIR").is_none()
}

impl Selection {
    /// The selection of this build as it runs, where `chosen`, as
    /// `SHAMAN_IDENTITY_STORE` names a store, does not override it. Cargo sets
    /// `CARGO_MANIFEST_DIR` for whatever it runs, which those programs pass
    /// on to theirs, and a Shaman installed and run as it ships never has it.
    pub(crate) fn for_this_build(chosen: Option<IdentityStoreChoice>) -> Self {
        Self::for_build(
            cfg!(debug_assertions),
            std::env::var_os("CARGO_MANIFEST_DIR").is_some(),
            chosen,
        )
    }

    /// The selection of a debug build, or a release one, run by Cargo or
    /// not, where `chosen`, as `SHAMAN_IDENTITY_STORE` names a store, does not
    /// override it.
    pub(crate) fn for_build(
        debug_build: bool,
        run_by_cargo: bool,
        chosen: Option<IdentityStoreChoice>,
    ) -> Self {
        match chosen {
            Some(store) => Self::Chosen {
                store,
                shipped: !debug_build && !run_by_cargo,
            },
            None if debug_build => Self::DebugBuild,
            None if run_by_cargo => Self::CargoRun,
            None => Self::ReleaseBuild,
        }
    }

    /// Where it keeps a new key.
    pub(crate) fn creation(self) -> Creation {
        match self {
            Self::ReleaseBuild => Creation::HardwareFirst,
            Self::DebugBuild | Self::CargoRun => Creation::Only(IdentityStoreChoice::File),
            Self::Chosen { store, .. } => Creation::Only(store),
        }
    }

    /// `SHAMAN_IDENTITY_STORE`'s choice of `store`, as a build Cargo runs,
    /// which every test is, makes it.
    #[cfg(test)]
    pub(crate) fn chosen(store: IdentityStoreChoice) -> Self {
        Self::Chosen {
            store,
            shipped: false,
        }
    }

    /// Whether a key kept in the file is moved into the platform credential
    /// store, where the machine's identity policy has not allowed the file:
    /// a release build's is, as is one `SHAMAN_IDENTITY_STORE=system` names
    /// that store for; a store `SHAMAN_IDENTITY_STORE` names is the only one
    /// it touches, and a debug build, or one Cargo runs, touches none.
    pub(crate) fn moves_file_into_store(self) -> bool {
        match self {
            Self::ReleaseBuild
            | Self::Chosen {
                store: IdentityStoreChoice::System,
                ..
            } => true,
            Self::DebugBuild
            | Self::CargoRun
            | Self::Chosen {
                store: IdentityStoreChoice::File | IdentityStoreChoice::Hardware,
                ..
            } => false,
        }
    }

    /// Whether its user chose software over the build's own choice, which
    /// the Log warns of.
    pub(crate) fn chose_software(self) -> bool {
        matches!(
            self,
            Self::Chosen {
                store: IdentityStoreChoice::System | IdentityStoreChoice::File,
                ..
            }
        )
    }

    /// Whether the Log warns that a key got from where software keeps it is
    /// not hardware-backed: wherever this build ships, whatever chose the
    /// store, as the notice its Clients raise is; a debug build, or one
    /// Cargo runs, keeps its key in software quietly.
    pub(crate) fn warns_of_software(self) -> bool {
        match self {
            Self::ReleaseBuild => true,
            Self::Chosen { shipped, .. } => shipped,
            Self::DebugBuild | Self::CargoRun => false,
        }
    }

    /// What the Log warns of a key got from where software keeps it, where
    /// [`Self::warns_of_software`] says it does: how to move it to hardware,
    /// or, where `SHAMAN_IDENTITY_STORE` chooses software, which would keep
    /// its replacement too, to unset that first.
    pub(crate) fn software_warning(self) -> Option<String> {
        if !self.warns_of_software() {
            return None;
        }
        const MOVES: &str = "where this machine's hardware can keep it, Move to hardware in \
                             /serve, or `shaman server identity rotate --yes`, moves it there";
        Some(match self {
            Self::Chosen {
                store: store @ (IdentityStoreChoice::System | IdentityStoreChoice::File),
                ..
            } => format!(
                "Server identity key is kept in software, not hardware-backed, as \
                 SHAMAN_IDENTITY_STORE={store} chooses: unset SHAMAN_IDENTITY_STORE, and then, \
                 {MOVES}"
            ),
            _ => format!("Server identity key is kept in software, not hardware-backed: {MOVES}"),
        })
    }

    /// Why a key the file keeps is moved into the platform credential store,
    /// or stays in the file, as [`Self::moves_file_into_store`] says, as the
    /// Log says.
    pub(crate) fn why_for_key_file(self) -> String {
        match self {
            Self::ReleaseBuild => {
                "release builds keep a key already kept in software there rather than in a file"
                    .to_owned()
            }
            Self::Chosen {
                store: IdentityStoreChoice::Hardware,
                ..
            } => "SHAMAN_IDENTITY_STORE=hardware names the store a new key is kept in, and moves \
                  no key already kept"
                .to_owned(),
            _ => self.why(),
        }
    }

    /// Why a new key is kept where it selects, as the Log says: for a
    /// release build, in hardware first.
    pub(crate) fn why(self) -> String {
        match self {
            Self::ReleaseBuild => "release builds keep it in hardware where they can".to_owned(),
            Self::DebugBuild => {
                "debug builds keep it there unless SHAMAN_IDENTITY_STORE=system".to_owned()
            }
            Self::CargoRun => {
                "builds Cargo runs keep it there unless SHAMAN_IDENTITY_STORE=system".to_owned()
            }
            Self::Chosen { store, .. } => format!("SHAMAN_IDENTITY_STORE={store} keeps it there"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Release builds keep a new key in hardware first, and debug builds and
    /// builds Cargo runs, whatever their profile, quietly in the file;
    /// `SHAMAN_IDENTITY_STORE` overrides any of them, naming the one store a
    /// new key is kept in.
    #[test]
    fn the_build_selects_the_store_and_shaman_identity_store_overrides_it() {
        use IdentityStoreChoice::{File, Hardware, System};

        assert_eq!(
            Selection::for_build(false, false, None).creation(),
            Creation::HardwareFirst
        );
        assert_eq!(
            Selection::for_build(true, false, None).creation(),
            Creation::Only(File)
        );
        assert_eq!(
            Selection::for_build(false, true, None).creation(),
            Creation::Only(File)
        );
        assert_eq!(
            Selection::for_build(true, true, None).creation(),
            Creation::Only(File)
        );
        assert_eq!(
            Selection::for_build(false, true, None).why(),
            "builds Cargo runs keep it there unless SHAMAN_IDENTITY_STORE=system"
        );
        for debug_build in [false, true] {
            for run_by_cargo in [false, true] {
                for chosen in [Hardware, System, File] {
                    let selection = Selection::for_build(debug_build, run_by_cargo, Some(chosen));
                    assert_eq!(selection.creation(), Creation::Only(chosen));
                    assert_eq!(selection.chose_software(), chosen != Hardware);
                    assert_eq!(selection.moves_file_into_store(), chosen == System);
                    assert_eq!(
                        selection.warns_of_software(),
                        !debug_build && !run_by_cargo,
                        "only a build as it ships warns of a key in software"
                    );
                }
            }
        }
        assert_eq!(
            Selection::ReleaseBuild.software_warning().as_deref(),
            Some(
                "Server identity key is kept in software, not hardware-backed: where this \
                 machine's hardware can keep it, Move to hardware in /serve, or `shaman server \
                 identity rotate --yes`, moves it there"
            )
        );
        for store in [System, File] {
            assert_eq!(
                Selection::Chosen {
                    store,
                    shipped: true
                }
                .software_warning(),
                Some(format!(
                    "Server identity key is kept in software, not hardware-backed, as \
                     SHAMAN_IDENTITY_STORE={store} chooses: unset SHAMAN_IDENTITY_STORE, and \
                     then, where this machine's hardware can keep it, Move to hardware in \
                     /serve, or `shaman server identity rotate --yes`, moves it there"
                )),
                "a replacement {store} keeps is no move to hardware"
            );
        }
        assert_eq!(Selection::DebugBuild.software_warning(), None);
        assert!(Selection::ReleaseBuild.warns_of_software());
        assert!(!Selection::DebugBuild.warns_of_software());
        assert!(!Selection::CargoRun.warns_of_software());
        assert!(Selection::ReleaseBuild.moves_file_into_store());
        assert!(!Selection::DebugBuild.moves_file_into_store());
        assert!(!Selection::CargoRun.moves_file_into_store());

        assert_eq!("hardware".parse::<IdentityStoreChoice>().unwrap(), Hardware);
        assert_eq!("system".parse::<IdentityStoreChoice>().unwrap(), System);
        assert_eq!("file".parse::<IdentityStoreChoice>().unwrap(), File);
        for chosen in [Hardware, System, File] {
            assert_eq!(
                chosen.to_string().parse::<IdentityStoreChoice>().unwrap(),
                chosen
            );
        }
        let error = "keychain".parse::<IdentityStoreChoice>().unwrap_err();
        assert_eq!(
            error.to_string(),
            "the identity store is `hardware`, `system` or `file`, not \"keychain\""
        );
    }

    /// This build, run by Cargo as every test is, keeps a new key in the
    /// file whatever its profile — a debug build, or a release one Cargo
    /// runs — so no test's Server keeps one in the store of the machine it
    /// runs on unless `SHAMAN_IDENTITY_STORE` chooses it.
    #[test]
    fn a_build_cargo_runs_selects_the_file_whatever_its_profile() {
        let selected = Selection::for_this_build(None);
        let expected = if cfg!(debug_assertions) {
            Selection::DebugBuild
        } else {
            Selection::CargoRun
        };
        assert_eq!(selected, expected);
        assert_eq!(
            selected.creation(),
            Creation::Only(IdentityStoreChoice::File)
        );
    }
}
