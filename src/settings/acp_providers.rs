//! What the Server declares of each ACP Provider's Settings under
//! `provider.<id>` (ADR-0091) beside what `shaman-protocol` does, and how a
//! Config Document's entry for one is read, adopted and told.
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
//! without asking is the user's. An `acp` definition's `env` is told no
//! Sidekick at all beyond its variables' names, as no diagnostic tells it.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{APPROVAL_POSTURE_ACCESS, OutsideEdit, ServerSide, SidekickAccess};
use crate::protocol::{
    AcpEnv, AcpLaunch, AcpPermissions, EffectiveSettings, NATIVE_PROVIDER_IDS, ProviderId,
    SettingMutation, SettingsDiagnostic, SettingsDiagnosticSeverity, SettingsSnapshot,
    settings::{AcpProviderSetting, AcpProviderSettingDescriptor, keys::*},
};

/// What the Server declares of one of an ACP Provider's Settings.
struct Declaration {
    /// What a Sidekick may do with it.
    sidekick: SidekickAccess,
    /// The members of its value whose values no Sidekick is told, only their
    /// names: each an object of the value, told as the list of its keys.
    withheld: &'static [&'static str],
    /// What becomes of an edit of its Config Document by anything but this
    /// Server.
    outside_edit: OutsideEdit,
    /// The pin a Config Document's `value` of it makes, or why it makes none,
    /// in words following "because", naming nothing of the value.
    read: fn(&Value) -> Result<SettingMutationValue, String>,
    /// What it accepts, for a diagnostic and a Sidekick.
    expected: fn() -> String,
}

/// A pinned value of one of an ACP Provider's Settings, before it is put on
/// the Provider it is of.
enum SettingMutationValue {
    Enabled(bool),
    DisplayName(String),
    Permissions(AcpPermissions),
    Launch(AcpLaunch),
}

/// What the Server declares of `setting`. The compiler holds this to every
/// Setting an ACP Provider takes, as it holds `server_declaration` to every
/// Setting of the schema.
fn declaration(setting: AcpProviderSetting) -> Declaration {
    match setting {
        AcpProviderSetting::Enabled => Declaration {
            sidekick: SidekickAccess::ReadOnly {
                why: "it decides whether Shaman starts a provider's program, which is the \
                      user's to choose",
            },
            withheld: &[],
            outside_edit: OutsideEdit::AtNextStart,
            read: |value| {
                value
                    .as_bool()
                    .map(SettingMutationValue::Enabled)
                    .ok_or_else(|| format!("its value is not {}", expected_boolean()))
            },
            expected: expected_boolean,
        },
        AcpProviderSetting::DisplayName => Declaration {
            sidekick: SidekickAccess::ReadOnly {
                why: "it is the name the user knows a provider by, which no agent may give \
                      another",
            },
            withheld: &[],
            outside_edit: OutsideEdit::AtNextStart,
            read: |value| match value {
                Value::String(name) if !name.trim().is_empty() => {
                    Ok(SettingMutationValue::DisplayName(name.clone()))
                }
                _ => Err(format!("its value is not {}", expected_display_name())),
            },
            expected: expected_display_name,
        },
        AcpProviderSetting::Permissions => Declaration {
            sidekick: APPROVAL_POSTURE_ACCESS,
            withheld: &[],
            outside_edit: OutsideEdit::AtNextStart,
            read: |value| match serde_json::from_value::<AcpPermissions>(value.clone()) {
                Ok(permissions) if permissions != AcpPermissions::Unknown => {
                    Ok(SettingMutationValue::Permissions(permissions))
                }
                _ => Err(format!("its value is not {}", expected_permissions())),
            },
            expected: expected_permissions,
        },
        AcpProviderSetting::Launch => Declaration {
            sidekick: SidekickAccess::ReadOnly {
                why: "it names a program Shaman runs as the user",
            },
            withheld: &["env"],
            outside_edit: OutsideEdit::AtNextStart,
            read: |value| read_launch(value).map(SettingMutationValue::Launch),
            expected: expected_launch,
        },
    }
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
    "a definition of how to start the provider: an object of \"command\", an absolute path, \
     one beginning with ~, or a bare name found on PATH, and optionally \"args\", a list of \
     strings, and \"env\", an object of strings"
        .to_owned()
}

/// The launch definition a Config Document spells as `value`, or why it is
/// none, naming no value: a launch definition is read strictly, so a key
/// misspelt in one is told of rather than started without.
fn read_launch(value: &Value) -> Result<AcpLaunch, String> {
    const TAKES: [&str; 3] = ["command", "args", "env"];
    let Value::Object(members) = value else {
        return Err(format!("its value is not {}", expected_launch()));
    };
    if let Some(stray) = members.keys().find(|name| !TAKES.contains(&name.as_str())) {
        return Err(format!(
            "it holds {stray:?}, which a provider's definition does not take; it takes \
             \"command\", \"args\" and \"env\""
        ));
    }
    let command = match members.get("command") {
        Some(Value::String(command)) => command.clone(),
        Some(_) => return Err("its command is not a string".to_owned()),
        None => return Err("it names no command".to_owned()),
    };
    let args = match members.get("args") {
        None => Vec::new(),
        Some(Value::Array(args)) => args
            .iter()
            .map(|arg| arg.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "its args are not a list of strings".to_owned())?,
        Some(_) => return Err("its args are not a list of strings".to_owned()),
    };
    let env = match members.get("env") {
        None => AcpEnv::default(),
        Some(Value::Object(variables)) => AcpEnv::new(
            variables
                .iter()
                .map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect::<Option<_>>()
                .ok_or_else(|| "its env is not an object of strings".to_owned())?,
        ),
        Some(_) => return Err("its env is not an object of strings".to_owned()),
    };
    let launch = AcpLaunch { command, args, env };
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
        settings.provider.acp.keys().flat_map(move |provider| {
            AcpProviderSetting::ALL
                .into_iter()
                .map(|setting| Self {
                    setting,
                    provider: provider.clone(),
                })
                .filter(move |entry| entry.is_pinned_in(settings))
        })
    }

    pub fn key(&self) -> String {
        self.setting.key(&self.provider)
    }

    /// What a Client reads of it.
    pub fn descriptor(&self) -> &'static AcpProviderSettingDescriptor {
        self.setting.descriptor()
    }

    /// Whether `settings` hold a pin of it.
    fn is_pinned_in(&self, settings: &EffectiveSettings) -> bool {
        self.in_force(settings) != self.setting.reset(&self.provider)
    }

    /// The pin `settings` hold of it, or none.
    fn in_force(&self, settings: &EffectiveSettings) -> SettingMutation {
        self.setting.in_force(&self.provider, settings)
    }

    /// The value in force as a Sidekick is told it: as [`ServerSide::value`]
    /// spells it, save that each member the Setting withholds is told as the
    /// names of what it holds alone.
    pub fn told_a_sidekick(&self, settings: &EffectiveSettings) -> Value {
        withheld(self.setting, self.value(settings))
    }

    /// Shaman's own value where nothing pins it, as a Config Document would
    /// spell it: `null` where that is the Provider's source's to say, or
    /// where nothing stands in for a pin at all.
    pub fn default_value(&self) -> Value {
        match self.setting {
            AcpProviderSetting::Permissions => {
                Value::String(AcpPermissions::default().as_wire_value().to_owned())
            }
            AcpProviderSetting::Enabled
            | AcpProviderSetting::DisplayName
            | AcpProviderSetting::Launch => Value::Null,
        }
    }
}

impl ServerSide for AcpProviderEntry {
    fn sidekick(&self) -> SidekickAccess {
        declaration(self.setting).sidekick
    }

    fn outside_edit(&self) -> OutsideEdit {
        declaration(self.setting).outside_edit
    }

    /// The pin in force as a Config Document spells it, and `null` where
    /// there is none, since none stands in for it.
    fn value(&self, settings: &EffectiveSettings) -> Value {
        super::pin_for(&self.in_force(settings))
            .1
            .unwrap_or(Value::Null)
    }

    fn pin(&self, value: &Value) -> Option<SettingMutation> {
        let read = (declaration(self.setting).read)(value).ok()?;
        Some(pinning(&self.provider, read))
    }

    fn expected(&self) -> String {
        (declaration(self.setting).expected)()
    }
}

/// `value` with each member `setting` withholds told as its names alone.
fn withheld(setting: AcpProviderSetting, mut value: Value) -> Value {
    if let Value::Object(members) = &mut value {
        for name in declaration(setting).withheld {
            if let Some(Value::Object(held)) = members.get(*name) {
                let names = held.keys().cloned().map(Value::String).collect();
                members.insert((*name).to_owned(), Value::Array(names));
            }
        }
    }
    value
}

/// The change pinning `value` of its Setting for `provider`.
fn pinning(provider: &ProviderId, value: SettingMutationValue) -> SettingMutation {
    let provider = provider.clone();
    match value {
        SettingMutationValue::Enabled(value) => SettingMutation::ProviderAcpEnabled {
            provider,
            value: Some(value),
        },
        SettingMutationValue::DisplayName(value) => SettingMutation::ProviderAcpDisplayName {
            provider,
            value: Some(value),
        },
        SettingMutationValue::Permissions(value) => SettingMutation::ProviderAcpPermissions {
            provider,
            value: Some(value),
        },
        SettingMutationValue::Launch(value) => SettingMutation::ProviderAcpLaunch {
            provider,
            value: Some(value),
        },
    }
}

/// Puts the pin `mutation` makes of an ACP Provider's Setting on `settings`,
/// keeping no entry that pins nothing. A change of any other Setting leaves
/// them as they are.
pub(super) fn put(settings: &mut EffectiveSettings, mutation: &SettingMutation) {
    let Some((_, provider)) = AcpProviderSetting::of_mutation(mutation) else {
        return;
    };
    let entry = settings.provider.acp.entry(provider.clone()).or_default();
    match mutation {
        SettingMutation::ProviderAcpEnabled { value, .. } => entry.enabled = *value,
        SettingMutation::ProviderAcpDisplayName { value, .. } => {
            entry.display_name.clone_from(value);
        }
        SettingMutation::ProviderAcpPermissions { value, .. } => entry.permissions = *value,
        SettingMutation::ProviderAcpLaunch { value, .. } => entry.launch.clone_from(value),
        _ => {}
    }
    if entry.is_empty() {
        settings.provider.acp.remove(provider);
    }
}

/// Why this Server would not write `mutation` to a Config Document, where it
/// is a change of an ACP Provider's Setting the loader would not read back:
/// one naming an ID no ACP Provider may take, or pinning a value its Setting
/// refuses. Its words follow "because" and name no value.
pub(super) fn refusal(mutation: &SettingMutation) -> Option<String> {
    let (setting, provider) = AcpProviderSetting::of_mutation(mutation)?;
    if let Some(refusal) = ProviderId::acp_refusal(provider.as_str()) {
        return Some(refusal.reason().to_owned());
    }
    let value = super::pin_for(mutation).1?;
    (declaration(setting).read)(&value).err()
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
            Ok(read) => {
                put(&mut snapshot.settings, &pinning(&provider, read));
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
/// was `changed`, and any Setting declaring [`OutsideEdit::Followed`], is
/// taken from what the stack `said`, and every other one the stack says
/// something else of gets a diagnostic, as a Setting of the schema does.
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
            let key = entry.key();
            let saying = entry.in_force(&said.settings);
            if entry.outside_edit() == OutsideEdit::Followed || changed == Some(key.as_str()) {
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
