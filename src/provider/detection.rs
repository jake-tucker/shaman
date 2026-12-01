//! Finding the ACP Providers installed on this machine without starting any of them (ADR-0091).
//!
//! An ACP Provider found here is one the user installed for themselves and never asked Shaman to
//! use, so finding it costs nothing and says nothing: only the file system is looked at, a `stat`
//! of each place a curated program may live, and no process is spawned. Whether what is found
//! really speaks ACP, starts, or lets Shaman in is asked only once the user enables it, since one
//! found here is offered disabled ([`ProviderSource::AutoDetected`]).
//!
//! What is looked for is one declarative table, [`CURATED`]: each entry is a Provider ID, the
//! name a reader knows it by, the programs that launch it, the arguments and environment that
//! start it speaking ACP over its stdio, and the places beyond `PATH` its own installer puts it.
//! An entry goes by the ACP Registry's ID for the same program, so an install from the Registry
//! shadows what was found here (**Manual > Registry > Auto-detected**). Antigravity CLI is the
//! exception: `agy acp` is found as `antigravity-cli`, never as the Registry's `antigravity-acp`,
//! which is a different program with Models of its own, so installing that one never shadows this.
//!
//! The table names no program whose name says too little to be sure what it is (`agent`, `bob`,
//! `muse`, `nova`, `pool`), and nothing a Native Provider runs on (`codex`, `claude`, `copilot`,
//! nor their ACP adapters `codex-acp`, `claude-agent-acp` and `copilot-language-server`): a Native
//! Provider is Shaman's own, and an ACP adapter of one is added by hand under an ID of the user's.
//!
//! A program is found as the machine would run it: on Unix a file with an executable bit, and on
//! Windows a file with an extension `PATHEXT` names (`.exe`, `.cmd`, `.bat`, `.com`), as a shell
//! finds an npm install's `.cmd` shim. What is found is launched by the path it was found at.

use std::{ffi::OsString, path::PathBuf};

use crate::protocol::{ProviderId, ProviderSource};

use super::AcpProvider;

/// One program Shaman looks for, and how it launches as an ACP Provider once found.
#[derive(Debug)]
pub(crate) struct Curated {
    /// The Provider ID it is offered under: the ACP Registry's for the same program.
    pub(crate) id: &'static str,
    pub(crate) display_name: &'static str,
    /// The names it may be installed under, the first found winning.
    pub(crate) executables: &'static [&'static str],
    /// What makes it speak ACP over its stdio.
    pub(crate) args: &'static [&'static str],
    /// Set over the environment it inherits from the Server.
    pub(crate) env: &'static [(&'static str, &'static str)],
    /// Where its own installer puts it, looked in after `PATH`.
    pub(crate) beyond_path: &'static [Place],
    /// What signs the user in to it outside Shaman, where that is known better than it says.
    pub(crate) sign_in: Option<&'static str>,
}

/// A directory a program's installer puts it in, beneath a directory each machine has its own of.
#[derive(Debug)]
pub(crate) struct Place {
    beneath: Beneath,
    /// The directory's own path beneath that one, one component at a time.
    path: &'static [&'static str],
    on: Platforms,
}

#[derive(Debug)]
enum Beneath {
    /// The user's home.
    Home,
    /// `%LOCALAPPDATA%`.
    LocalAppData,
}

/// Which platforms a [`Place`] is looked in on.
#[derive(Debug)]
enum Platforms {
    Every,
    Unix,
    Windows,
}

impl Platforms {
    fn include(&self, platform: Platform) -> bool {
        match self {
            Self::Every => true,
            Self::Unix => platform.is_unix(),
            Self::Windows => !platform.is_unix(),
        }
    }
}

const fn home(path: &'static [&'static str], on: Platforms) -> Place {
    Place {
        beneath: Beneath::Home,
        path,
        on,
    }
}

const LOCAL_BIN: &[&str] = &[".local", "bin"];

/// Every program Shaman looks for, by Provider ID.
pub(crate) const CURATED: &[Curated] = &[
    Curated {
        id: "amp-acp",
        display_name: "Amp",
        executables: &["amp-acp"],
        args: &[],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "antigravity-cli",
        display_name: "Antigravity CLI",
        executables: &["agy"],
        // Plain `acp`, never `--process-per-session`, whose worker processes flood its logs:
        // Shaman's Broker reaches it over a stdio relay instead.
        args: &["acp"],
        // Its self-updater flashes a console window on Windows and races over one lock file
        // between concurrent processes.
        env: &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")],
        beyond_path: &[
            home(LOCAL_BIN, Platforms::Unix),
            Place {
                beneath: Beneath::LocalAppData,
                path: &["agy", "bin"],
                on: Platforms::Windows,
            },
        ],
        sign_in: Some("sign in by running agy outside Shaman, then try again"),
    },
    Curated {
        id: "auggie",
        display_name: "Auggie CLI",
        executables: &["auggie"],
        args: &["--acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "cline",
        display_name: "Cline",
        executables: &["cline"],
        args: &["--acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "cursor",
        display_name: "Cursor",
        executables: &["cursor-agent"],
        args: &["acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "factory-droid",
        display_name: "Factory Droid",
        executables: &["droid"],
        args: &["exec", "--output-format", "acp-daemon"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "gemini",
        display_name: "Gemini CLI",
        executables: &["gemini"],
        args: &["--acp"],
        env: &[],
        beyond_path: &[],
        sign_in: Some("sign in by running gemini outside Shaman, then try again"),
    },
    Curated {
        id: "goose",
        display_name: "goose",
        executables: &["goose"],
        args: &["acp"],
        env: &[],
        beyond_path: &[home(LOCAL_BIN, Platforms::Unix)],
        sign_in: Some("run goose configure outside Shaman, then try again"),
    },
    Curated {
        id: "kilo",
        display_name: "Kilo",
        executables: &["kilo", "kilocode"],
        args: &["acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "kimi-code",
        display_name: "Kimi Code",
        executables: &["kimi"],
        args: &["acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "kiro",
        display_name: "Kiro CLI",
        executables: &["kiro-cli"],
        args: &["acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "mistral-vibe",
        display_name: "Mistral Vibe",
        executables: &["vibe-acp"],
        args: &[],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "opencode",
        display_name: "OpenCode",
        executables: &["opencode"],
        args: &["acp"],
        env: &[],
        beyond_path: &[
            home(&[".opencode", "bin"], Platforms::Every),
            home(LOCAL_BIN, Platforms::Every),
        ],
        sign_in: Some("run opencode auth login outside Shaman, then try again"),
    },
    Curated {
        id: "pi-acp",
        display_name: "pi ACP",
        executables: &["pi-acp"],
        args: &[],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "qwen-code",
        display_name: "Qwen Code",
        executables: &["qwen"],
        args: &["--acp", "--experimental-skills"],
        env: &[],
        beyond_path: &[],
        sign_in: Some("sign in by running qwen outside Shaman, then try again"),
    },
    Curated {
        id: "stakpak",
        display_name: "Stakpak",
        executables: &["stakpak"],
        args: &["acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
    Curated {
        id: "vtcode",
        display_name: "VT Code",
        executables: &["vtcode"],
        args: &["acp"],
        env: &[],
        beyond_path: &[],
        sign_in: None,
    },
];

/// How a machine finds a program: by Unix's executable bit, or Windows's `PATHEXT`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Platform {
    #[cfg(any(not(windows), test))]
    Unix,
    #[cfg(any(windows, test))]
    Windows,
}

impl Platform {
    /// The platform Shaman runs on.
    pub(crate) const CURRENT: Self = {
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(not(windows))]
        {
            Self::Unix
        }
    };

    fn is_unix(self) -> bool {
        match self {
            #[cfg(any(not(windows), test))]
            Self::Unix => true,
            #[cfg(any(windows, test))]
            Self::Windows => false,
        }
    }
}

/// What finding a program on a machine reads of it: its `PATH` and `PATHEXT`, and the
/// directories each user has their own of.
#[derive(Clone, Debug)]
pub(crate) struct Machine {
    platform: Platform,
    path: Option<OsString>,
    /// Read only where Windows finds programs by it.
    #[cfg(any(windows, test))]
    pathext: Option<OsString>,
    home: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
}

impl Machine {
    /// This machine, as the Server's own environment describes it, with `home` as its home.
    pub(crate) fn this_one(home: Option<PathBuf>) -> Self {
        Self {
            platform: Platform::CURRENT,
            path: std::env::var_os("PATH"),
            #[cfg(any(windows, test))]
            pathext: std::env::var_os("PATHEXT"),
            home,
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        }
    }

    /// A machine on `platform` with nothing on it to find: no `PATH`, and no home.
    #[cfg(test)]
    pub(crate) fn bare(platform: Platform) -> Self {
        Self {
            platform,
            path: None,
            pathext: None,
            home: None,
            local_app_data: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_path(mut self, path: impl Into<OsString>) -> Self {
        self.path = Some(path.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_pathext(mut self, pathext: impl Into<OsString>) -> Self {
        self.pathext = Some(pathext.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    #[cfg(test)]
    pub(crate) fn with_local_app_data(mut self, local_app_data: impl Into<PathBuf>) -> Self {
        self.local_app_data = Some(local_app_data.into());
        self
    }

    /// Every ACP Provider in [`CURATED`] installed on this machine, offered as found here and
    /// launched by the path it was found at. Reads the file system and starts nothing.
    pub(crate) fn detect(&self) -> Vec<AcpProvider> {
        let on_path = self.path_directories();
        CURATED
            .iter()
            .filter_map(|curated| {
                let mut directories = on_path.clone();
                directories.extend(self.places(curated.beyond_path));
                let found = curated
                    .executables
                    .iter()
                    .find_map(|name| self.find(name, &directories))?;
                Some(curated.launched_from(found))
            })
            .collect()
    }

    /// The directories `PATH` lists, as this machine reads it. One named relative to wherever
    /// the Server stands says nothing of what is installed, and is passed over.
    fn path_directories(&self) -> Vec<PathBuf> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let listed: Vec<PathBuf> = match self.platform {
            #[cfg(any(not(windows), test))]
            Platform::Unix => std::env::split_paths(path).collect(),
            #[cfg(any(windows, test))]
            Platform::Windows => super::harness::path_directories(path),
        };
        listed
            .into_iter()
            .filter(|directory| directory.is_absolute())
            .collect()
    }

    /// The directories `places` name on this machine, those of other platforms and beneath a
    /// directory it has none of passed over.
    fn places(&self, places: &[Place]) -> Vec<PathBuf> {
        places
            .iter()
            .filter(|place| place.on.include(self.platform))
            .filter_map(|place| {
                let beneath = match place.beneath {
                    Beneath::Home => self.home.as_deref(),
                    Beneath::LocalAppData => self.local_app_data.as_deref(),
                }?;
                Some(
                    place
                        .path
                        .iter()
                        .fold(beneath.to_path_buf(), |path, part| path.join(part)),
                )
            })
            .collect()
    }

    /// The first file in `directories` this machine would run as `name`.
    fn find(&self, name: &str, directories: &[PathBuf]) -> Option<PathBuf> {
        match self.platform {
            #[cfg(any(not(windows), test))]
            Platform::Unix => directories
                .iter()
                .map(|directory| directory.join(name))
                .find(|candidate| runnable_on_unix(candidate)),
            #[cfg(any(windows, test))]
            Platform::Windows => {
                super::harness::find_launchable(name, directories, self.pathext.as_deref())
            }
        }
    }
}

/// Whether `path` is a file Unix would run: one with an executable bit. A Windows host running
/// Shaman's tests of a Unix machine has no such bit, and takes any file.
#[cfg(any(not(windows), test))]
fn runnable_on_unix(path: &std::path::Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

impl Curated {
    /// This program as an ACP Provider found on this machine at `found`.
    fn launched_from(&self, found: PathBuf) -> AcpProvider {
        let name = self.display_name;
        let provider = AcpProvider::new(
            ProviderId::new(self.id),
            ProviderSource::AutoDetected,
            name,
            found.into_os_string(),
        )
        .with_args(self.args.iter().copied())
        .with_env(self.env.iter().copied())
        .with_install_fix(format!(
            "install {name} again, or turn it off in Shaman's settings"
        ));
        match self.sign_in {
            Some(sign_in) => provider.with_sign_in_fix(sign_in),
            None => provider,
        }
    }
}

#[cfg(test)]
mod tests;
