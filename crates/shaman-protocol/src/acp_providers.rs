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

impl fmt::Display for AcpProviderIdRefusal {
    /// Why, in words following "because".
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => formatter.write_str(
                "a provider ID is lowercase letters, digits, - and _, beginning with a letter or \
                 digit",
            ),
            Self::TooLong => write!(
                formatter,
                "a provider ID is at most {ACP_PROVIDER_ID_MAX_CHARS} characters"
            ),
            Self::Native => formatter.write_str(
                "it is the ID of a provider built into Shaman, which no ACP provider may take",
            ),
        }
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

    /// Whether this ID may name an ACP Provider: whether it does is a
    /// question of what this Server hosts, which an ID cannot say.
    pub fn may_name_an_acp_provider(&self) -> bool {
        Self::acp_refusal(self.as_str()).is_none()
    }
}

/// Where a Provider comes from, so far as whether it is enabled by default
/// goes: the user's own act enables one, and Shaman merely finding one on
/// `PATH` does not, so Shaman never starts a program the user did not choose
/// (CONTEXT.md: Provider Enablement). A Manual definition wins over a Registry
/// install, which wins over one detected, and the variants are ordered so:
/// the least source offering an ID is the one it runs from. Told only on the
/// loopback management API, so it carries no fallback for a kind it does not
/// know: a machine's Client and Server are one release.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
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
    /// Where a Client takes a Provider a Server's Model Catalog lists, or one
    /// it builds in, to come from, so far as whether it is on goes: a Native
    /// Provider's ID is Native, and any other is one the user chose, by hand
    /// or from the Registry, since a Server lists no Provider it merely found
    /// until the user turns it on (ADR-0091). A Client knows no more of where
    /// a Provider comes from than that.
    pub fn of_catalogued(provider: &ProviderId) -> Self {
        if provider.is_native() {
            Self::Native
        } else {
            Self::Manual
        }
    }

    /// Whether a Provider from this source is enabled where nothing pins it:
    /// on for ACP Providers explicitly installed from the Registry or defined by
    /// hand, off for built-in Native Providers and passively auto-detected ACP
    /// binaries until the user turns them on.
    pub const fn enabled_by_default(self) -> bool {
        matches!(self, Self::Manual | Self::Registry)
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

/// One of an ACP Provider's Settings and the pin a change makes of it: a
/// value, or `None` to take the pin out. Every one is a pin and nothing else,
/// so `None` leaves no built-in value in force but the Provider's own: its
/// source's enablement, the name its source gives it, `ask`, or no
/// definition by hand.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "name", content = "value", rename_all = "camelCase")]
pub enum AcpProviderPin {
    Enabled(Option<bool>),
    DisplayName(Option<String>),
    Permissions(Option<AcpPermissions>),
    /// The Provider's definition by hand. This is the one way a definition
    /// reaches a Config Document: `PUT /v1/providers/manual/{id}`
    /// writes it through this pin and the Server's one writer, so the two
    /// can never disagree about what a definition may hold.
    #[serde(rename = "acp")]
    Launch(Option<AcpLaunch>),
}

impl AcpProviderPin {
    /// Puts this pin on what a Config Document pins of its Provider.
    pub fn put_on(self, pinned: &mut AcpProviderSettings) {
        match self {
            Self::Enabled(value) => pinned.enabled = value,
            Self::DisplayName(value) => pinned.display_name = value,
            Self::Permissions(value) => pinned.permissions = value,
            Self::Launch(value) => pinned.launch = value,
        }
    }

    /// Whether this pins a value rather than taking one out.
    pub fn pins(&self) -> bool {
        match self {
            Self::Enabled(value) => value.is_some(),
            Self::DisplayName(value) => value.is_some(),
            Self::Permissions(value) => value.is_some(),
            Self::Launch(value) => value.is_some(),
        }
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
    /// What a Config Document calls each member of a definition, in the order
    /// a reader is told them.
    pub const COMMAND: &'static str = "command";
    pub const ARGS: &'static str = "args";
    pub const ENV: &'static str = "env";
    pub const MEMBERS: [&'static str; 3] = [Self::COMMAND, Self::ARGS, Self::ENV];

    /// What a Sidekick is told of this definition: all of it but the values
    /// of its `env`, of which it is told the names alone (ADR-0043).
    pub fn outline(&self) -> AcpLaunchOutline {
        AcpLaunchOutline {
            command: self.command.clone(),
            args: self.args.clone(),
            env: self.env.names().map(str::to_owned).collect(),
        }
    }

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

/// An [`AcpLaunch`] as a Sidekick, or a read-only surface, is told it: its
/// `env` as the names of its variables, so no value of one is there to tell.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AcpLaunchOutline {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
}

/// Whether `text` holds a NUL or a line break, which no command line carries.
fn breaks_a_line(text: &str) -> bool {
    text.contains(['\0', '\r', '\n'])
}

/// Whether `command` names a path relative to wherever Shaman happens to run:
/// neither absolute, nor beginning with `~` as a Workspace Root may, nor a bare
/// name that `PATH` finds. Absolute is as the platform has it, so on Windows a
/// path needs its drive or share: `\my-acp` or `/usr/local/bin/my-acp` there
/// names a place on whichever drive the Server runs from, which is relative. A
/// bare name holds no separator of either platform and no drive, so on Unix
/// `C:\my-acp` is no bare name either, but a Windows path written down there.
fn is_relative_path(command: &str) -> bool {
    let path = Path::new(command);
    if path.is_absolute() || path.starts_with("~") {
        return false;
    }
    let mut components = path.components();
    let one_name = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    );
    let bare = one_name && !command.contains(['/', '\\']) && !names_a_drive(command);
    !bare
}

/// Whether `command` begins with a Windows drive, as `C:` does.
fn names_a_drive(command: &str) -> bool {
    let mut characters = command.chars();
    matches!(
        (characters.next(), characters.next()),
        (Some(drive), Some(':')) if drive.is_ascii_alphabetic()
    )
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
            "my-acp",
            "qwen_code",
            "0acp",
            "a",
            &"a".repeat(64),
        ] {
            assert_eq!(ProviderId::acp_refusal(id), None, "{id}");
        }
        for id in [
            "", "-acp", "_acp", "My-Acp", "my.acp", "my acp", "my\tacp", "acpé",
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
            assert!(!ProviderId::new(id).may_name_an_acp_provider());
        }
    }

    #[test]
    fn a_command_is_absolute_begins_with_a_tilde_or_is_a_bare_name_and_need_not_exist() {
        #[cfg(windows)]
        let absolute = [
            r"C:\Program Files\acp\my-acp.exe",
            r"\\server\share\my-acp.exe",
        ];
        #[cfg(not(windows))]
        let absolute = ["/opt/acp/bin/my-acp", "/usr/local/bin/no-such-acp"];
        for command in absolute
            .into_iter()
            .chain(["~/.local/bin/my-acp", "~", "my-acp", "agy.exe"])
        {
            assert_eq!(launch(command).refusal(), None, "{command}");
        }
        for command in [
            "./my-acp",
            "bin/my-acp",
            "../my-acp",
            ".",
            "~other/bin/my-acp",
        ] {
            assert_eq!(
                launch(command).refusal(),
                Some(AcpLaunchRefusal::RelativeCommand),
                "{command}"
            );
        }
        assert_eq!(launch("").refusal(), Some(AcpLaunchRefusal::EmptyCommand));
        for command in ["my-acp\0", "my-acp\n--acp", "my-acp\r"] {
            assert_eq!(
                launch(command).refusal(),
                Some(AcpLaunchRefusal::CommandBreaksALine),
                "{command:?}"
            );
        }
    }

    /// On Windows a path from the root of no drive in particular resolves
    /// against whichever drive the Server runs from, so it is relative.
    #[cfg(windows)]
    #[test]
    fn on_windows_a_path_needs_its_drive_or_share() {
        for command in [r"\my-acp.exe", "/usr/local/bin/my-acp", r"C:my-acp.exe"] {
            assert_eq!(
                launch(command).refusal(),
                Some(AcpLaunchRefusal::RelativeCommand),
                "{command}"
            );
        }
        assert_eq!(launch(r"~\bin\my-acp.exe").refusal(), None);
    }

    /// On Unix a backslash or a drive is no part of a bare name, but a
    /// Windows path a shared Config Document carries.
    #[cfg(not(windows))]
    #[test]
    fn on_unix_a_windows_path_is_no_bare_name() {
        for command in [r"C:\acp\my-acp.exe", r"my\acp", "C:my-acp", r"~\bin\my-acp"] {
            assert_eq!(
                launch(command).refusal(),
                Some(AcpLaunchRefusal::RelativeCommand),
                "{command}"
            );
        }
    }

    #[test]
    fn arguments_and_env_carry_no_line_breaks_and_env_names_no_equals_sign() {
        let with = |args: &[&str], env: AcpEnv| AcpLaunch {
            command: "my-acp".to_owned(),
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
    fn a_sidekick_is_told_an_env_by_its_names_alone() {
        let launch = AcpLaunch {
            command: "my-acp".to_owned(),
            args: vec!["--acp".to_owned()],
            env: AcpEnv::from([("TOKEN", "a-secret-value"), ("MODE", "fast")]),
        };
        assert_eq!(
            serde_json::to_value(launch.outline()).unwrap(),
            serde_json::json!({ "command": "my-acp", "args": ["--acp"], "env": ["MODE", "TOKEN"] })
        );
    }

    #[test]
    fn an_env_is_debugged_by_its_names_alone_and_serialized_whole() {
        let env = AcpEnv::from([("TOKEN", "a-secret-value")]);
        let debugged = format!(
            "{:?}",
            AcpLaunch {
                command: "my-acp".to_owned(),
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
    fn native_and_auto_detected_providers_are_off_by_default() {
        assert!(!ProviderSource::Native.enabled_by_default());
        assert!(ProviderSource::Manual.enabled_by_default());
        assert!(ProviderSource::Registry.enabled_by_default());
        assert!(!ProviderSource::AutoDetected.enabled_by_default());
    }
}
