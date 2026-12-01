//! What the Server declares of each ACP Provider's Settings under
//! `provider.<id>` (ADR-0091) beside what `shaman-protocol` does, and how a
//! Config Document's entry for one is read, adopted and told.
//!
//! These Settings are one for every ID an ACP Provider may take, so none can
//! be a [`SettingDescriptor`](crate::protocol::settings::SettingDescriptor)
//! of the schema, naming one key. They are declared in two halves of their
//! own instead: `ACP_PROVIDER_SCHEMA` in `shaman-protocol` holds what every
//! Client reads of each, and [`declaration`] here what only the Server needs,
//! as `server_declaration` holds it of the schema's Settings.
//!
//! An entry is read for any ID an ACP Provider may take, whether or not
//! anything on this machine installs or detects that Provider: a pin of one
//! that is not there is inert, and says nothing, so a Config Document shared
//! across machines reads cleanly on each. What is told of is an ID no ACP
//! Provider may take, an `acp` definition under a Native Provider's ID, a key
//! no ACP Provider takes, and a value its Setting does not accept, each
//! without the value.
//!
//! Every one of these Settings takes effect at the next start when anything
//! but this Server edits the document (ADR-0067), so an Agent able to write it
//! can neither have Shaman run a command nor enable a Provider live. And a
//! Sidekick reads each of them but changes none (ADR-0043): what starts a
//! program, decides whether one is started, names it, or bounds what it may do
//! without asking is the user's. An `acp` definition's `env` values are told no
//! Sidekick at all, only their names, since what a Sidekick is told of a
//! definition is its [`AcpLaunch::outline`].

use std::{borrow::Cow, collections::BTreeSet};

use serde_json::Value;

use super::{APPROVAL_POSTURE_ACCESS, OutsideEdit, SidekickAccess, SidekickSetting};
use crate::protocol::{
    AcpEnv, AcpLaunch, AcpPermissions, AcpProviderPin, EffectiveSettings, NATIVE_PROVIDER_IDS,
    ProviderId, SettingMutation, SettingScope, SettingsDiagnostic, SettingsDiagnosticSeverity,
    SettingsSnapshot,
    settings::{AcpProviderSetting, AcpProviderSettingDescriptor, SettingGroup, keys::*},
};

/// What becomes of an outside edit of every one of an ACP Provider's
/// Settings: it waits for the next start, as ADR-0091 has it of them all, so
/// that nothing an Agent writes to a Config Document starts a program or
/// enables a Provider while the Server runs. None may be followed, so no
/// Setting declares otherwise.
const OUTSIDE_EDIT: OutsideEdit = OutsideEdit::AtNextStart;

/// What the Server declares of one of an ACP Provider's Settings.
struct Declaration {
    /// What a Sidekick may do with it.
    sidekick: SidekickAccess,
    /// The pin a Config Document's `value` of it makes, or why it makes none,
    /// in words following "because", naming nothing of the value.
    read: fn(&Value) -> Result<AcpProviderPin, String>,
    /// What a Sidekick is told of a value of it, read off the typed value, so
    /// it can tell no more than the type gives it to.
    told: fn(&AcpProviderPin) -> Value,
    /// What it accepts, for a diagnostic and a Sidekick.
    expected: fn() -> String,
}

/// What the Server declares of `setting`: the Server's half of an ACP
/// Provider's Settings, beside `ACP_PROVIDER_SCHEMA`, the Client's, as
/// `server_declaration` is beside `SCHEMA` (ADR-0091). The compiler holds this
/// to every Setting an ACP Provider takes, as it holds `server_declaration` to
/// every Setting of the schema.
fn declaration(setting: AcpProviderSetting) -> Declaration {
    match setting {
        AcpProviderSetting::Enabled => Declaration {
            sidekick: SidekickAccess::ReadOnly {
                why: "it decides whether Shaman starts a provider's program, which is the \
                      user's to choose",
            },
            read: |value| {
                value
                    .as_bool()
                    .map(|enabled| AcpProviderPin::Enabled(Some(enabled)))
                    .ok_or_else(|| format!("its value is not {}", expected_boolean()))
            },
            told: spelled,
            expected: expected_boolean,
        },
        AcpProviderSetting::DisplayName => Declaration {
            sidekick: SidekickAccess::ReadOnly {
                why: "it is the name the user knows a provider by, which no agent may give \
                      another",
            },
            read: |value| match value {
                Value::String(name) if !name.trim().is_empty() => {
                    Ok(AcpProviderPin::DisplayName(Some(name.clone())))
                }
                _ => Err(format!("its value is not {}", expected_display_name())),
            },
            told: spelled,
            expected: expected_display_name,
        },
        AcpProviderSetting::Permissions => Declaration {
            sidekick: APPROVAL_POSTURE_ACCESS,
            read: |value| match serde_json::from_value::<AcpPermissions>(value.clone()) {
                Ok(permissions) if permissions != AcpPermissions::Unknown => {
                    Ok(AcpProviderPin::Permissions(Some(permissions)))
                }
                _ => Err(format!("its value is not {}", expected_permissions())),
            },
            told: spelled,
            expected: expected_permissions,
        },
        AcpProviderSetting::Launch => Declaration {
            sidekick: SidekickAccess::ReadOnly {
                why: "it names a program Shaman runs as the user",
            },
            read: |value| read_launch(value).map(|launch| AcpProviderPin::Launch(Some(launch))),
            // Its `env` is the user's alone, and may hold a secret: a Sidekick
            // is told the names of its variables and none of their values.
            told: |pin| match pin {
                AcpProviderPin::Launch(Some(launch)) => {
                    serde_json::to_value(launch.outline()).expect("an outline always serializes")
                }
                _ => Value::Null,
            },
            expected: expected_launch,
        },
    }
}

/// The value `pin` pins, as a Config Document spells it, or `null` where it
/// pins none.
fn spelled(pin: &AcpProviderPin) -> Value {
    super::pinned_value(pin).unwrap_or(Value::Null)
}

fn expected_boolean() -> String {
    "one of true or false".to_owned()
}

fn expected_display_name() -> String {
    "a name: a string that is not blank".to_owned()
}

fn expected_permissions() -> String {
    let spelled =
        AcpPermissions::ALL.map(|permissions| format!("{:?}", permissions.as_wire_value()));
    match spelled.split_last() {
        Some((last, rest)) => format!("one of {}, or {last}", rest.join(", ")),
        None => unreachable!("an ACP posture has values"),
    }
}

fn expected_launch() -> String {
    let [command, args, env] = AcpLaunch::MEMBERS;
    format!(
        "a definition of how to start the provider: an object of {command:?}, an absolute path, \
         one beginning with ~, or a bare name found on PATH, and optionally {args:?}, a list of \
         strings, and {env:?}, an object of strings"
    )
}

/// The launch definition a Config Document spells as `value`, or why it is
/// none, naming no value: a launch definition is read strictly, so a key
/// misspelt in one is told of rather than started without.
fn read_launch(value: &Value) -> Result<AcpLaunch, String> {
    let [command, args, env] = AcpLaunch::MEMBERS;
    let Value::Object(members) = value else {
        return Err(format!("its value is not {}", expected_launch()));
    };
    if let Some(stray) = members
        .keys()
        .find(|name| !AcpLaunch::MEMBERS.contains(&name.as_str()))
    {
        return Err(format!(
            "it holds {stray:?}, which a provider's definition does not take; it takes \
             {command:?}, {args:?} and {env:?}"
        ));
    }
    let not_args = || format!("its {args} are not a list of strings");
    let not_env = || format!("its {env} is not an object of strings");
    let launch = AcpLaunch {
        command: match members.get(command) {
            Some(Value::String(command)) => command.clone(),
            Some(_) => return Err(format!("its {command} is not a string")),
            None => return Err(format!("it names no {command}")),
        },
        args: match members.get(args) {
            None => Vec::new(),
            Some(Value::Array(given)) => given
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(not_args)?,
            Some(_) => return Err(not_args()),
        },
        env: match members.get(env) {
            None => AcpEnv::default(),
            Some(Value::Object(variables)) => AcpEnv::new(
                variables
                    .iter()
                    .map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                    .collect::<Option<_>>()
                    .ok_or_else(not_env)?,
            ),
            Some(_) => return Err(not_env()),
        },
    };
    match launch.refusal() {
        Some(refusal) => Err(refusal.to_string()),
        None => Ok(launch),
    }
}

/// One ACP Provider's Setting: one of [`AcpProviderSetting`], of the Provider
/// `provider`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcpProviderEntry {
    pub setting: AcpProviderSetting,
    pub provider: ProviderId,
}

impl AcpProviderEntry {
    /// The Setting `key` names, where it is one of an ACP Provider's.
    pub fn of_key(key: &str) -> Option<Self> {
        AcpProviderSetting::of_key(key).map(|(setting, provider)| Self { setting, provider })
    }

    /// Every Setting `settings` pin of every ACP Provider, by ID and in the
    /// order a surface lists a Provider's Settings.
    pub fn pinned(settings: &EffectiveSettings) -> impl Iterator<Item = Self> + '_ {
        settings.provider.acp.iter().flat_map(|(provider, pinned)| {
            AcpProviderSetting::ALL
                .into_iter()
                .filter(|setting| setting.pinned_in(Some(pinned)).pins())
                .map(|setting| Self {
                    setting,
                    provider: provider.clone(),
                })
        })
    }

    /// What a Client reads of it.
    pub fn descriptor(&self) -> &'static AcpProviderSettingDescriptor {
        self.setting.descriptor()
    }

    /// What becomes of an edit of its Config Document by anything but this
    /// Server, which is the same of every one.
    pub fn outside_edit(&self) -> OutsideEdit {
        OUTSIDE_EDIT
    }

    /// The pin `settings` hold of it, or none.
    fn in_force(&self, settings: &EffectiveSettings) -> SettingMutation {
        self.setting.in_force(&self.provider, settings)
    }
}

impl SidekickSetting for AcpProviderEntry {
    fn key(&self) -> Cow<'static, str> {
        Cow::Owned(self.setting.key(&self.provider))
    }

    fn label(&self) -> &'static str {
        self.descriptor().label
    }

    fn description(&self) -> &'static str {
        self.descriptor().description
    }

    fn group(&self) -> SettingGroup {
        self.descriptor().group
    }

    fn scope(&self) -> SettingScope {
        self.descriptor().scope
    }

    fn access(&self) -> SidekickAccess {
        declaration(self.setting).sidekick
    }

    /// The pin in force as a Sidekick is told it, and `null` where there is
    /// none, since none stands in for it.
    fn told(&self, settings: &EffectiveSettings) -> Value {
        let pin = self
            .setting
            .pinned_in(settings.acp_provider(&self.provider));
        (declaration(self.setting).told)(&pin)
    }

    /// Shaman's own value where nothing pins it: `null` where that is the
    /// Provider's source's to say, or where nothing stands in for a pin.
    fn told_default(&self) -> Value {
        match self.setting {
            AcpProviderSetting::Permissions => {
                Value::String(AcpPermissions::default().as_wire_value().to_owned())
            }
            AcpProviderSetting::Enabled
            | AcpProviderSetting::DisplayName
            | AcpProviderSetting::Launch => Value::Null,
        }
    }

    fn reset(&self) -> SettingMutation {
        self.setting.reset(&self.provider)
    }

    fn pin_from(&self, value: &Value) -> Option<SettingMutation> {
        let pin = (declaration(self.setting).read)(value).ok()?;
        Some(SettingMutation::ProviderAcp {
            provider: self.provider.clone(),
            pin,
        })
    }

    fn accepts(&self) -> String {
        (declaration(self.setting).expected)()
    }
}

/// Puts the pin `mutation` makes of an ACP Provider's Setting on `settings`,
/// keeping no entry that pins nothing. A change of any other Setting leaves
/// them as they are.
pub(super) fn put(settings: &mut EffectiveSettings, mutation: &SettingMutation) {
    let SettingMutation::ProviderAcp { provider, pin } = mutation else {
        return;
    };
    let entry = settings.provider.acp.entry(provider.clone()).or_default();
    pin.clone().put_on(entry);
    if entry.is_empty() {
        settings.provider.acp.remove(provider);
    }
}

/// Why this Server would not write `mutation` to a Config Document, where it
/// is a change of an ACP Provider's Setting the loader would not read back:
/// one naming an ID no ACP Provider may take, or pinning a value its Setting
/// refuses. Its words follow "because" and name no value.
pub(super) fn refusal(mutation: &SettingMutation) -> Option<String> {
    let SettingMutation::ProviderAcp { provider, pin } = mutation else {
        return None;
    };
    if let Some(refusal) = ProviderId::acp_refusal(provider.as_str()) {
        return Some(refusal.to_string());
    }
    let value = super::pinned_value(pin)?;
    (declaration(pin.setting()).read)(&value).err()
}

/// Reads the entry a Config Document holds for `id` beneath `provider`, whose
/// key is `key`, into `snapshot`: each Setting an ACP Provider takes that it
/// pins with a value the Setting accepts, and a diagnostic for everything
/// else, naming no value. `id` is no Native Provider's, whose entry the schema
/// reads.
pub(super) fn apply_entry(
    path: &std::path::Path,
    id: &str,
    value: &Value,
    snapshot: &mut SettingsSnapshot,
) {
    let key = format!("{PROVIDER}.{id}");
    let warn = |snapshot: &mut SettingsSnapshot, key: String, message: String| {
        snapshot.diagnostics.push(SettingsDiagnostic {
            severity: SettingsDiagnosticSeverity::Warning,
            file: path.to_path_buf(),
            key: Some(key),
            message,
        });
    };
    if let Some(refusal) = ProviderId::acp_refusal(id) {
        warn(snapshot, key, format!("ignored because {refusal}"));
        return;
    }
    let Value::Object(members) = value else {
        warn(
            snapshot,
            key,
            "ignored because it should be an object of settings".to_owned(),
        );
        return;
    };
    let provider = ProviderId::new(id);
    for (name, value) in members {
        let key = format!("{key}.{name}");
        let Some(setting) = AcpProviderSetting::named(name) else {
            warn(
                snapshot,
                key,
                "ignored because it is not a setting an ACP provider takes".to_owned(),
            );
            continue;
        };
        match (declaration(setting).read)(value) {
            Ok(pin) => {
                put(
                    &mut snapshot.settings,
                    &SettingMutation::ProviderAcp {
                        provider: provider.clone(),
                        pin,
                    },
                );
                snapshot.pinned.insert(key, path.to_path_buf());
            }
            Err(reason) => warn(snapshot, key, format!("ignored because {reason}")),
        }
    }
}

/// Whether `key` is an `acp` definition beneath a Native Provider's ID, which
/// is reserved to it for good, so no ACP Provider is defined there.
pub(super) fn is_reserved_definition(key: &str) -> bool {
    key.strip_prefix(PROVIDER)
        .and_then(|rest| rest.strip_prefix('.'))
        .and_then(|rest| rest.strip_suffix(ACP_PROVIDER_LAUNCH))
        .and_then(|id| id.strip_suffix('.'))
        .is_some_and(|id| NATIVE_PROVIDER_IDS.contains(&id))
}

/// What a diagnostic says of an `acp` definition beneath a Native
/// Provider's ID.
pub(super) const RESERVED_DEFINITION: &str = "ignored because this ID is a provider built into \
     Shaman, which no ACP provider may take; define the ACP provider under an ID of its own";

/// What [`super::next_in_force`] does of every ACP Provider's Settings: what
/// was `changed` is taken from what the stack `said`, and every other one the
/// stack says something else of gets a diagnostic, as a Setting of the schema
/// does. None is followed ([`OUTSIDE_EDIT`]), so nothing else is taken.
pub(super) fn next_in_force(
    in_force: &SettingsSnapshot,
    said: &SettingsSnapshot,
    changed: Option<&str>,
    next: &mut SettingsSnapshot,
) {
    let providers = in_force
        .settings
        .provider
        .acp
        .keys()
        .chain(said.settings.provider.acp.keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    for provider in providers {
        for setting in AcpProviderSetting::ALL {
            let entry = AcpProviderEntry {
                setting,
                provider: provider.clone(),
            };
            let key = entry.key().into_owned();
            let saying = entry.in_force(&said.settings);
            if changed == Some(key.as_str()) {
                put(&mut next.settings, &saying);
                match said.pinned.get(&key) {
                    Some(document) => {
                        next.pinned.insert(key, document.clone());
                    }
                    None => {
                        next.pinned.remove(&key);
                    }
                }
            } else if saying != entry.in_force(&next.settings)
                && let Some(document) = said.pinned.get(&key).or_else(|| in_force.pinned.get(&key))
            {
                next.diagnostics.push(SettingsDiagnostic {
                    severity: SettingsDiagnosticSeverity::AtNextStart,
                    file: document.clone(),
                    key: Some(key),
                    message: super::AT_NEXT_START.to_owned(),
                });
            }
        }
    }
}

#[cfg(test)]
#[path = "acp_providers/tests.rs"]
mod tests;
