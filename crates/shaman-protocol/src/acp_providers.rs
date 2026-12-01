//! What a Config Document says of an ACP Provider under `provider.<id>`
//! (ADR-0091): whether it is enabled, the name a reader knows it by, its
//! Approval Posture, and, for one the user defines by hand, the command that
//! starts it. Every one of them is a pin, never a default, since the default
//! of an ACP Provider's enablement is its source's to give. A pin naming an ID
//! nothing on this machine installs or detects is inert, so one Config
//! Document can be shared across machines.
//!
//! The rules an ID and a launch definition are held to live here, so the
//! Server's loader, the Server's own edits, and any Client form agree on them.
//! None of what they say names a value: a refusal reaches the Log, and an
//! `env` value is for the Provider's process alone.

use std::{
    collections::BTreeMap,
    fmt,
    path::{Component, Path},
};

use serde::{Deserialize, Serialize};

use crate::{AcpPermissions, ProviderId};

/// The most characters an ACP Provider's ID may have.
pub const ACP_PROVIDER_ID_MAX_CHARS: usize = 64;

/// Why a name is no ACP Provider's ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AcpProviderIdRefusal {
    /// It is not lowercase letters, digits, `-` and `_` beginning with a
    /// letter or digit: empty, dotted, spaced or capitalised, say.
    Malformed,
    /// It runs past [`ACP_PROVIDER_ID_MAX_CHARS`].
    TooLong,
    /// It is a Native Provider's, reserved to it for good.
    Native,
}

impl AcpProviderIdRefusal {
    /// Why, in words following "because".
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Malformed => {
                "a provider ID is lowercase letters, digits, - and _, beginning with a letter or \
                 digit"
            }
            Self::TooLong => "a provider ID is at most 64 characters",
            Self::Native => {
                "it is the ID of a provider built into Shaman, which no ACP provider may take"
            }
        }
    }
}

impl fmt::Display for AcpProviderIdRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.reason())
    }
}

impl ProviderId {
    /// Why `id` may not name an ACP Provider, or `None` where it may: one of
    /// `[a-z0-9][a-z0-9_-]*`, at most [`ACP_PROVIDER_ID_MAX_CHARS`] long, and
    /// no Native Provider's. So an ID is never dotted, which keeps it one
    /// name of a Config Document's key path.
    pub fn acp_refusal(id: &str) -> Option<AcpProviderIdRefusal> {
        let mut characters = id.chars();
        let well_formed = characters
            .next()
            .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
            && characters.all(|rest| {
                rest.is_ascii_lowercase() || rest.is_ascii_digit() || rest == '-' || rest == '_'
            });
        if !well_formed {
            Some(AcpProviderIdRefusal::Malformed)
        } else if id.len() > ACP_PROVIDER_ID_MAX_CHARS {
            Some(AcpProviderIdRefusal::TooLong)
        } else if crate::NATIVE_PROVIDER_IDS.contains(&id) {
            Some(AcpProviderIdRefusal::Native)
        } else {
            None
        }
    }

    /// Whether this ID may name an ACP Provider.
    pub fn is_acp(&self) -> bool {
        Self::acp_refusal(self.as_str()).is_none()
    }
}

/// Where a Provider comes from, so far as whether it is enabled by default
/// goes: the user's own act enables one, and Shaman merely finding one on
/// `PATH` does not, so Shaman never starts a program the user did not choose
/// (CONTEXT.md: Provider Enablement). A Manual definition wins over a Registry
/// install, which wins over one detected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderSource {
    /// Built into Shaman.
    Native,
    /// Defined by hand, as `provider.<id>.acp`.
    Manual,
    /// Installed from the ACP Registry.
    Registry,
    /// Found on `PATH` by Shaman alone.
    AutoDetected,
}

impl ProviderSource {
    /// Whether a Provider from this source is enabled where nothing pins it.
    pub const fn enabled_by_default(self) -> bool {
        !matches!(self, Self::AutoDetected)
    }
}

/// What a Config Document pins of one ACP Provider. Each field is a pin and
/// `None` where nothing pins it; an entry pinning nothing is not kept.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpProviderSettings {
    /// Whether the user has the Provider on, where they said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// The name a reader knows the Provider by, over whatever its source
    /// calls it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Its Approval Posture (ADR-0093), `ask` where nothing pins it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<AcpPermissions>,
    /// How to start it, for a Provider the user defines by hand: the
    /// document's `provider.<id>.acp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<AcpLaunch>,
}

impl AcpProviderSettings {
    /// Whether this pins nothing at all.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// How Shaman starts an ACP Provider the user defines by hand: `command`, run
/// with `args`, its environment the Server's own with `env` laid over it,
/// literally and with nothing interpolated. Whether `command` is there is
/// told when the Provider is wanted, not when it is written down.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct AcpLaunch {
    /// An absolute path, one beginning with `~`, or a bare name found on
    /// `PATH`.
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "AcpEnv::is_empty")]
    pub env: AcpEnv,
}

impl AcpLaunch {
    /// Why this definition may not start a Provider, or `None` where it may.
    pub fn refusal(&self) -> Option<AcpLaunchRefusal> {
        let command = self.command.as_str();
        if command.is_empty() {
            return Some(AcpLaunchRefusal::EmptyCommand);
        }
        if breaks_a_line(command) {
            return Some(AcpLaunchRefusal::CommandBreaksALine);
        }
        if is_relative_path(command) {
            return Some(AcpLaunchRefusal::RelativeCommand);
        }
        if let Some(place) = self.args.iter().position(|arg| breaks_a_line(arg)) {
            return Some(AcpLaunchRefusal::ArgumentBreaksALine { place: place + 1 });
        }
        for (place, (name, value)) in self.env.0.iter().enumerate() {
            let place = place + 1;
            if name.is_empty() {
                return Some(AcpLaunchRefusal::EmptyEnvName { place });
            }
            if name.contains('=') || breaks_a_line(name) {
                return Some(AcpLaunchRefusal::EnvNameMalformed { place });
            }
            if value.contains('\0') {
                return Some(AcpLaunchRefusal::EnvValueHoldsNul { name: name.clone() });
            }
        }
        None
    }
}

/// Whether `text` holds a NUL or a line break, which no command line carries.
fn breaks_a_line(text: &str) -> bool {
    text.contains(['\0', '\r', '\n'])
}

/// Whether `command` names a path relative to wherever Shaman happens to run:
/// neither absolute, nor beginning with `~` as a Workspace Root may, nor a bare
/// name that `PATH` finds. A path from the root of a drive counts as absolute
/// on Windows, so a Config Document shared with a Mac or Linux machine says
/// nothing there of a command it names as `/usr/local/bin/agent`: that it is
/// not there is told when the Provider is wanted, as for any missing command.
fn is_relative_path(command: &str) -> bool {
    let path = Path::new(command);
    if path.is_absolute() || path.has_root() || path.starts_with("~") {
        return false;
    }
    let mut components = path.components();
    let bare = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    ) && !command.chars().any(std::path::is_separator);
    !bare
}

/// Why a launch definition may not start a Provider. None of it names a value
/// but an `env` variable's name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AcpLaunchRefusal {
    EmptyCommand,
    CommandBreaksALine,
    RelativeCommand,
    /// The argument at `place`, counted from one.
    ArgumentBreaksALine {
        place: usize,
    },
    /// The variable at `place` of `env`, in the order of its names, counted
    /// from one.
    EmptyEnvName {
        place: usize,
    },
    EnvNameMalformed {
        place: usize,
    },
    EnvValueHoldsNul {
        name: String,
    },
}

impl fmt::Display for AcpLaunchRefusal {
    /// Why, in words following "because".
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyCommand => formatter.write_str("its command is empty"),
            Self::CommandBreaksALine => {
                formatter.write_str("its command holds a NUL or a line break")
            }
            Self::RelativeCommand => formatter.write_str(
                "its command is a relative path; give an absolute path, one beginning with ~, or \
                 a bare name found on PATH",
            ),
            Self::ArgumentBreaksALine { place } => {
                write!(
                    formatter,
                    "its argument {place} holds a NUL or a line break"
                )
            }
            Self::EmptyEnvName { place } => {
                write!(formatter, "its env variable {place} has an empty name")
            }
            Self::EnvNameMalformed { place } => write!(
                formatter,
                "the name of its env variable {place} holds =, a NUL or a line break"
            ),
            Self::EnvValueHoldsNul { name } => {
                write!(
                    formatter,
                    "the value of its env variable {name} holds a NUL"
                )
            }
        }
    }
}

/// The variables laid over the Server's environment as an ACP Provider
/// starts. Their values go to that process alone, never to a Sidekick, a Peer
/// or the Log (ADR-0043), so this tells only their names where it is
/// formatted for debugging.
#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct AcpEnv(BTreeMap<String, String>);

impl AcpEnv {
    pub fn new(variables: BTreeMap<String, String>) -> Self {
        Self(variables)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The variables' names, in order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// Each variable and its value, for the process the Provider runs in.
    pub fn variables(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
    }
}

impl fmt::Debug for AcpEnv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AcpEnv")
            .field("names", &self.0.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl<const N: usize> From<[(&str, &str); N]> for AcpEnv {
    fn from(variables: [(&str, &str); N]) -> Self {
        Self(
            variables
                .into_iter()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn launch(command: &str) -> AcpLaunch {
        AcpLaunch {
            command: command.to_owned(),
            args: Vec::new(),
            env: AcpEnv::default(),
        }
    }

    #[test]
    fn an_acp_provider_id_is_a_lowercase_slug_of_at_most_64_and_never_a_native_providers() {
        for id in [
            "gemini",
            "my-agent",
            "qwen_code",
            "0agent",
            "a",
            &"a".repeat(64),
        ] {
            assert_eq!(ProviderId::acp_refusal(id), None, "{id}");
        }
        for id in [
            "",
            "-agent",
            "_agent",
            "My-Agent",
            "my.agent",
            "my agent",
            "my\tagent",
            "agént",
        ] {
            assert_eq!(
                ProviderId::acp_refusal(id),
                Some(AcpProviderIdRefusal::Malformed),
                "{id:?}"
            );
        }
        assert_eq!(
            ProviderId::acp_refusal(&"a".repeat(65)),
            Some(AcpProviderIdRefusal::TooLong)
        );
        for id in crate::NATIVE_PROVIDER_IDS {
            assert_eq!(
                ProviderId::acp_refusal(id),
                Some(AcpProviderIdRefusal::Native)
            );
            assert!(!ProviderId::new(id).is_acp());
        }
    }

    #[test]
    fn a_command_is_absolute_begins_with_a_tilde_or_is_a_bare_name_and_need_not_exist() {
        #[cfg(windows)]
        let absolute = r"C:\Program Files\agent\agent.exe";
        #[cfg(not(windows))]
        let absolute = "/opt/agent/bin/agent";
        for command in [
            absolute,
            "/usr/local/bin/no-such-agent",
            "~/.local/bin/agent",
            "~",
            "agent",
            "agy.exe",
        ] {
            assert_eq!(launch(command).refusal(), None, "{command}");
        }
        for command in ["./agent", "bin/agent", "../agent", ".", "~other/bin/agent"] {
            assert_eq!(
                launch(command).refusal(),
                Some(AcpLaunchRefusal::RelativeCommand),
                "{command}"
            );
        }
        assert_eq!(launch("").refusal(), Some(AcpLaunchRefusal::EmptyCommand));
        for command in ["agent\0", "agent\n--acp", "agent\r"] {
            assert_eq!(
                launch(command).refusal(),
                Some(AcpLaunchRefusal::CommandBreaksALine),
                "{command:?}"
            );
        }
    }

    #[test]
    fn arguments_and_env_carry_no_line_breaks_and_env_names_no_equals_sign() {
        let with = |args: &[&str], env: AcpEnv| AcpLaunch {
            command: "agent".to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            env,
        };
        assert_eq!(
            with(
                &["--acp", "a value with spaces = fine"],
                AcpEnv::from([("A", "b=c\nd")])
            )
            .refusal(),
            None,
            "an env value may hold anything but a NUL"
        );
        assert_eq!(
            with(&["--acp", "two\nlines"], AcpEnv::default()).refusal(),
            Some(AcpLaunchRefusal::ArgumentBreaksALine { place: 2 })
        );
        assert_eq!(
            with(&[], AcpEnv::from([("A", "1"), ("", "2")])).refusal(),
            Some(AcpLaunchRefusal::EmptyEnvName { place: 1 })
        );
        for name in ["A=B", "A\0", "A\n"] {
            assert_eq!(
                with(&[], AcpEnv::from([(name, "1")])).refusal(),
                Some(AcpLaunchRefusal::EnvNameMalformed { place: 1 }),
                "{name:?}"
            );
        }
        let held = with(&[], AcpEnv::from([("TOKEN", "se\0cret")]));
        let refusal = held.refusal().expect("a NUL in a value is refused");
        assert_eq!(
            refusal,
            AcpLaunchRefusal::EnvValueHoldsNul {
                name: "TOKEN".to_owned()
            }
        );
        assert!(!refusal.to_string().contains("se"), "{refusal}");
    }

    #[test]
    fn an_env_is_debugged_by_its_names_alone_and_serialized_whole() {
        let env = AcpEnv::from([("TOKEN", "a-secret-value")]);
        let debugged = format!(
            "{:?}",
            AcpLaunch {
                command: "agent".to_owned(),
                args: Vec::new(),
                env: env.clone(),
            }
        );
        assert!(debugged.contains("TOKEN"), "{debugged}");
        assert!(!debugged.contains("a-secret-value"), "{debugged}");
        assert_eq!(
            serde_json::to_value(&env).unwrap(),
            serde_json::json!({ "TOKEN": "a-secret-value" })
        );
    }

    #[test]
    fn only_a_provider_shaman_merely_found_is_off_by_default() {
        assert!(ProviderSource::Native.enabled_by_default());
        assert!(ProviderSource::Manual.enabled_by_default());
        assert!(ProviderSource::Registry.enabled_by_default());
        assert!(!ProviderSource::AutoDetected.enabled_by_default());
    }
}
