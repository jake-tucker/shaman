use std::{fs, path::Path};

use serde_json::json;

use super::*;
use crate::{
    protocol::{AcpProviderPin, AcpProviderSettings},
    settings::{ConfigDocuments, PRIMARY_CONFIG_FILE, SettingsMutationError},
};

const SECRET: &str = "an-acp-env-secret";

/// A Config Document under a fresh config root, read as the Server reads it.
fn loaded(text: &str) -> (tempfile::TempDir, ConfigDocuments, SettingsSnapshot) {
    let root = tempfile::tempdir().expect("create a config root");
    fs::write(root.path().join(PRIMARY_CONFIG_FILE), text).expect("write the document");
    let documents = ConfigDocuments::new(Some(root.path()));
    let snapshot = documents.load();
    (root, documents, snapshot)
}

fn document(root: &Path) -> String {
    fs::read_to_string(root.join(PRIMARY_CONFIG_FILE)).expect("read the document")
}

fn diagnosed(snapshot: &SettingsSnapshot) -> Vec<(&str, &str)> {
    snapshot
        .diagnostics
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.key.as_deref().unwrap_or_default(),
                diagnostic.message.as_str(),
            )
        })
        .collect()
}

fn gemini() -> ProviderId {
    ProviderId::new("gemini")
}

fn my_acp() -> ProviderId {
    ProviderId::new("my-acp")
}

/// An absolute command for the platform the test runs on.
fn absolute_command() -> &'static str {
    if cfg!(windows) {
        r"C:\acp\my-acp.exe"
    } else {
        "/usr/local/bin/my-acp"
    }
}

/// Every one of an ACP Provider's Settings waits for the next start where
/// anything but this Server edits the document, and none is a Sidekick's to
/// change.
#[test]
fn every_acp_provider_setting_waits_for_the_next_start_and_is_read_only_to_a_sidekick() {
    for setting in AcpProviderSetting::ALL {
        let entry = AcpProviderEntry {
            setting,
            provider: gemini(),
        };
        assert_eq!(
            entry.outside_edit(),
            OutsideEdit::AtNextStart,
            "{setting:?}"
        );
        assert!(
            matches!(entry.access(), SidekickAccess::ReadOnly { .. }),
            "{setting:?}"
        );
    }
    assert_eq!(
        AcpProviderSetting::Permissions.descriptor().sidekick,
        crate::protocol::settings::APPROVAL_POSTURE_ACCESS
    );
}

/// A pin of an ACP Provider nothing on this machine installs or detects
/// is inert, and taken quietly: the loader cannot tell, and a shared
/// Config Document should read cleanly wherever it lands.
#[test]
fn a_valid_pin_of_any_acp_provider_is_taken_quietly() {
    let (_root, _documents, snapshot) = loaded(&format!(
        r#"{{
          // Synced from another machine.
          "provider": {{
            "codex": {{ "enabled": false }},
            "gemini": {{ "enabled": true, "permissions": "dontAsk" }},
            "not-installed-here": {{ "displayName": "Elsewhere", "enabled": false }},
            "my-acp": {{
              "displayName": "My ACP",
              "permissions": "allowAll",
              "acp": {{
                "command": {command:?},
                "args": ["--acp"],
                "env": {{ "MY_ACP_TOKEN": "{SECRET}" }}
              }}
            }}
          }}
        }}"#,
        command = absolute_command(),
    ));
    assert_eq!(diagnosed(&snapshot), [] as [(&str, &str); 0]);
    let settings = &snapshot.settings;
    assert!(!settings.provider.codex.enabled);
    assert_eq!(
        settings.acp_provider(&gemini()),
        Some(&AcpProviderSettings {
            enabled: Some(true),
            permissions: Some(AcpPermissions::DontAsk),
            ..Default::default()
        })
    );
    assert_eq!(
        settings.acp_provider(&my_acp()),
        Some(&AcpProviderSettings {
            display_name: Some("My ACP".to_owned()),
            permissions: Some(AcpPermissions::AllowAll),
            launch: Some(AcpLaunch {
                command: absolute_command().to_owned(),
                args: vec!["--acp".to_owned()],
                env: AcpEnv::from([("MY_ACP_TOKEN", SECRET)]),
            }),
            ..Default::default()
        })
    );
    assert_eq!(
        settings.acp_permissions(&my_acp()),
        AcpPermissions::AllowAll
    );
    assert_eq!(
        snapshot.pinned_keys(),
        [
            "provider.codex.enabled",
            "provider.gemini.enabled",
            "provider.gemini.permissions",
            "provider.my-acp.acp",
            "provider.my-acp.displayName",
            "provider.my-acp.permissions",
            "provider.not-installed-here.displayName",
            "provider.not-installed-here.enabled",
        ]
    );
}

/// What no ACP Provider takes is told of, each alone and the rest of the
/// entry taken: an ID none may take, a definition under a Native
/// Provider's ID, a key none takes, and a value its Setting refuses. No
/// diagnostic names a value, since each reaches the Log.
#[test]
fn what_no_acp_provider_takes_is_diagnosed_alone_and_never_by_its_value() {
    let long = "a".repeat(65);
    let (_root, _documents, snapshot) = loaded(&format!(
        r#"{{
          "provider": {{
            "My ACP": {{ "enabled": true }},
            "{long}": {{ "enabled": true }},
            "codex": {{ "acp": {{ "command": "codex-acp" }}, "enabled": false }},
            "claude": {{ "displayName": "Mine" }},
            "gemini": {{
              "enabled": "{SECRET}",
              "permissions": "{SECRET}",
              "displayName": "  ",
              "permissionMode": "auto"
            }},
            "relative": {{ "acp": {{ "command": "./{SECRET}" }}, "enabled": true }},
            "stray": {{ "acp": {{ "command": "my-acp", "cwd": "{SECRET}" }} }},
            "env-nul": {{ "acp": {{ "command": "my-acp", "env": {{ "TOKEN": "{SECRET}\u0000" }} }} }},
            "env-name": {{ "acp": {{ "command": "my-acp", "env": {{ "A=B": "{SECRET}" }} }} }},
            "no-command": {{ "acp": {{ "args": ["{SECRET}"] }} }},
            "args": {{ "acp": {{ "command": "my-acp", "args": ["--acp", 1] }} }},
            "flat": "{SECRET}"
          }}
        }}"#
    ));
    let diagnostics = diagnosed(&snapshot);
    for (key, message) in &diagnostics {
        assert!(!message.contains(SECRET), "{key}: {message}");
    }
    let keys = diagnostics.iter().map(|(key, _)| *key).collect::<Vec<_>>();
    assert_eq!(
        keys,
        [
            "provider.My ACP",
            format!("provider.{long}").as_str(),
            "provider.codex.acp",
            "provider.claude.displayName",
            "provider.gemini.enabled",
            "provider.gemini.permissions",
            "provider.gemini.displayName",
            "provider.gemini.permissionMode",
            "provider.relative.acp",
            "provider.stray.acp",
            "provider.env-nul.acp",
            "provider.env-name.acp",
            "provider.no-command.acp",
            "provider.args.acp",
            "provider.flat",
        ]
    );
    let said = |key: &str| {
        diagnostics
            .iter()
            .find(|(diagnosed, _)| *diagnosed == key)
            .map(|(_, message)| *message)
            .unwrap_or_else(|| panic!("{key} is diagnosed"))
    };
    assert!(said("provider.My ACP").contains("lowercase"));
    assert!(said(&format!("provider.{long}")).contains("at most 64"));
    assert_eq!(said("provider.codex.acp"), RESERVED_DEFINITION);
    assert!(said("provider.gemini.enabled").contains("one of true or false"));
    assert!(said("provider.gemini.permissions").contains(r#""ask", "dontAsk", or "allowAll""#));
    assert!(said("provider.gemini.permissionMode").contains("not a setting an ACP provider"));
    assert!(said("provider.relative.acp").contains("relative path"));
    assert!(said("provider.stray.acp").contains("\"cwd\""));
    assert!(said("provider.env-nul.acp").contains("env variable TOKEN holds a NUL"));
    assert!(said("provider.env-name.acp").contains("env variable 1"));
    assert!(said("provider.no-command.acp").contains("no command"));
    assert!(said("provider.args.acp").contains("args are not a list of strings"));

    // What was taken beside them still stands.
    assert!(!snapshot.settings.provider.codex.enabled);
    assert_eq!(
        snapshot
            .settings
            .acp_provider(&ProviderId::new("relative"))
            .and_then(|pinned| pinned.enabled),
        Some(true)
    );
    for refused in ["gemini", "stray", "env-nul", "no-command", "args", "flat"] {
        assert_eq!(
            snapshot.settings.acp_provider(&ProviderId::new(refused)),
            None,
            "{refused} pins nothing"
        );
    }
}

/// A launch definition need not name a program that is there: whether it
/// is, is told when the Provider is wanted.
#[test]
fn a_command_that_is_not_there_is_taken_as_written() {
    let (_root, _documents, snapshot) = loaded(
        r#"{ "provider": { "my-acp": { "acp": { "command": "~/bin/no-such-acp" } },
             "bare": { "acp": { "command": "no-such-acp-on-path" } } } }"#,
    );
    assert_eq!(diagnosed(&snapshot), [] as [(&str, &str); 0]);
    assert_eq!(
        snapshot
            .settings
            .acp_provider(&my_acp())
            .and_then(|pinned| pinned.launch.as_ref())
            .map(|launch| launch.command.as_str()),
        Some("~/bin/no-such-acp")
    );
}

/// Each of an ACP Provider's Settings is written where its key says and
/// read back as it was written, leaving every other byte of the document as
/// its author wrote it, and a definition rewritten keeps the comments
/// written within it.
#[test]
fn an_acp_providers_settings_are_written_in_place_and_read_back() {
    let original = format!(
        r#"{{
  // My providers.
  "provider": {{
    "codex": {{ "enabled": true }}, // keep Codex
    "my-acp": {{
      "acp": {{
        "command": {command:?},
        "args": [
          // speak ACP
          "--acp"
        ],
        "env": {{
          // The token my provider signs in with.
          "MY_ACP_TOKEN": "{SECRET}"
        }}
      }}
    }}
  }}
}}
"#,
        command = absolute_command(),
    );
    let (root, documents, in_force) = loaded(&original);
    let changes = [
        SettingMutation::ProviderAcp {
            provider: gemini(),
            pin: AcpProviderPin::Enabled(Some(false)),
        },
        SettingMutation::ProviderAcp {
            provider: gemini(),
            pin: AcpProviderPin::Permissions(Some(AcpPermissions::AllowAll)),
        },
        SettingMutation::ProviderAcp {
            provider: my_acp(),
            pin: AcpProviderPin::DisplayName(Some("My ACP".to_owned())),
        },
        SettingMutation::ProviderAcp {
            provider: my_acp(),
            pin: AcpProviderPin::Launch(Some(AcpLaunch {
                command: absolute_command().to_owned(),
                args: vec!["--acp".to_owned()],
                env: AcpEnv::from([("MY_ACP_TOKEN", SECRET), ("MY_ACP_MODE", "fast")]),
            })),
        },
    ];
    let mut snapshot = in_force;
    for change in &changes {
        snapshot = documents
            .mutate(change, &snapshot)
            .expect("the change lands");
        let (setting, provider) = AcpProviderSetting::of_mutation(change).expect("an ACP change");
        assert_eq!(&setting.in_force(provider, &snapshot.settings), change);
    }
    assert_eq!(snapshot.diagnostics, []);
    assert_eq!(
        snapshot,
        documents.load(),
        "what is in force is what is read back"
    );
    let written = document(root.path());
    for kept in [
        "// My providers.",
        "\"codex\": { \"enabled\": true }, // keep Codex",
        "// The token my provider signs in with.",
        // A change of the definition's env alone leaves its args, comment,
        // lines and all, as the author wrote them.
        "\"args\": [\n          // speak ACP\n          \"--acp\"\n        ],",
    ] {
        assert!(written.contains(kept), "{kept:?} is kept in:\n{written}");
    }

    // Taking every pin away takes the entries that held only those pins, and
    // leaves the rest as the author wrote it.
    for change in changes.iter().rev() {
        let (setting, provider) = AcpProviderSetting::of_mutation(change).expect("an ACP change");
        snapshot = documents
            .mutate(&setting.reset(provider), &snapshot)
            .expect("the reset lands");
    }
    assert_eq!(snapshot.settings.provider.acp.len(), 0);
    let reset = document(root.path());
    assert!(!reset.contains("gemini"), "{reset}");
    assert!(!reset.contains(SECRET), "{reset}");
    assert!(
        reset.contains("\"codex\": { \"enabled\": true } // keep Codex"),
        "{reset}"
    );
    assert!(reset.contains("// My providers."), "{reset}");
}

/// A change this Server would not read back is refused before anything is
/// written: an ID no ACP Provider may take, or a definition its Setting
/// refuses.
#[test]
fn a_change_the_loader_would_not_read_back_is_refused_and_writes_nothing() {
    let (root, documents, in_force) = loaded("{}\n");
    for (change, says) in [
        (
            SettingMutation::ProviderAcp {
                provider: ProviderId::new("codex"),
                pin: AcpProviderPin::Enabled(Some(true)),
            },
            "built into Shaman",
        ),
        (
            SettingMutation::ProviderAcp {
                provider: ProviderId::new("my.acp"),
                pin: AcpProviderPin::Launch(None),
            },
            "lowercase",
        ),
        (
            SettingMutation::ProviderAcp {
                provider: my_acp(),
                pin: AcpProviderPin::Launch(Some(AcpLaunch {
                    command: "bin/my-acp".to_owned(),
                    args: Vec::new(),
                    env: AcpEnv::from([("TOKEN", SECRET)]),
                })),
            },
            "relative path",
        ),
        (
            SettingMutation::ProviderAcp {
                provider: my_acp(),
                pin: AcpProviderPin::DisplayName(Some(String::new())),
            },
            "not blank",
        ),
    ] {
        let Err(SettingsMutationError::Refused { reason, .. }) =
            documents.mutate(&change, &in_force)
        else {
            panic!("{change:?} is refused");
        };
        assert!(reason.contains(says), "{reason}");
        assert!(!reason.contains(SECRET), "{reason}");
    }
    assert_eq!(document(root.path()), "{}\n");
}

/// An outside edit of an ACP Provider's Settings is not adopted by a look,
/// nor by a change of anything else: nothing an Agent writes to the file
/// starts a program or enables a Provider until the next start (ADR-0067).
/// A diagnostic names each key that waits, never its value, and a change of
/// that very key from this Server adopts it.
#[test]
fn an_outside_edit_of_an_acp_provider_waits_for_the_next_start() {
    let (root, documents, in_force) = loaded("{}\n");
    let path = root.path().join(PRIMARY_CONFIG_FILE);
    fs::write(
        &path,
        format!(
            r#"{{ "provider": {{ "gemini": {{ "enabled": true, "permissions": "allowAll" }},
                 "my-acp": {{ "acp": {{ "command": "my-acp", "env": {{ "T": "{SECRET}" }} }} }} }} }}"#
        ),
    )
    .unwrap();

    let looked = documents.read_again(&in_force);
    assert_eq!(
        looked.settings, in_force.settings,
        "a look adopts none of it"
    );
    assert_eq!(looked.pinned, in_force.pinned);
    let waiting = looked
        .diagnostics
        .iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.severity, SettingsDiagnosticSeverity::AtNextStart);
            assert!(!diagnostic.message.contains(SECRET));
            diagnostic.key.as_deref().unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        waiting,
        [
            "provider.gemini.enabled",
            "provider.gemini.permissions",
            "provider.my-acp.acp",
        ]
    );

    let changed = documents
        .mutate(
            &SettingMutation::AppearanceShowIcons { value: Some(false) },
            &looked,
        )
        .expect("an unrelated change lands");
    assert_eq!(
        changed.settings.provider.acp.len(),
        0,
        "a change of something else adopts none of it"
    );
    assert_eq!(changed.diagnostics.len(), 3, "{:?}", changed.diagnostics);

    let enabled = documents
        .mutate(
            &SettingMutation::ProviderAcp {
                provider: gemini(),
                pin: AcpProviderPin::Enabled(Some(true)),
            },
            &changed,
        )
        .expect("a change of the key itself lands");
    assert_eq!(
        enabled.settings.acp_provider(&gemini()),
        Some(&AcpProviderSettings {
            enabled: Some(true),
            ..Default::default()
        }),
        "the key changed is adopted, and the edit beside it still waits"
    );
    assert_eq!(
        enabled
            .diagnostics
            .iter()
            .filter_map(|diagnostic| diagnostic.key.as_deref())
            .collect::<Vec<_>>(),
        ["provider.gemini.permissions", "provider.my-acp.acp"]
    );
    assert_eq!(
        documents.load().settings.provider.acp.len(),
        2,
        "the next start reads all of it"
    );
}

/// A Sidekick is told an ACP Provider's Settings as a Config Document spells
/// them, save an `env`, of which it is told the names alone; and it may
/// change none of them.
#[test]
fn a_sidekick_is_told_an_env_by_its_names_alone_and_changes_nothing() {
    let (_root, _documents, snapshot) = loaded(&format!(
        r#"{{ "provider": {{ "my-acp": {{ "permissions": "ask",
             "acp": {{ "command": "my-acp", "args": ["--acp"], "env": {{ "TOKEN": "{SECRET}" }} }} }} }} }}"#
    ));
    let pinned = AcpProviderEntry::pinned(&snapshot.settings).collect::<Vec<_>>();
    assert_eq!(
        pinned.iter().map(|entry| entry.key()).collect::<Vec<_>>(),
        ["provider.my-acp.permissions", "provider.my-acp.acp"]
    );
    let launch = AcpProviderEntry::of_key("provider.my-acp.acp").expect("an ACP setting");
    assert_eq!(
        launch.told(&snapshot.settings),
        json!({ "command": "my-acp", "args": ["--acp"], "env": ["TOKEN"] })
    );
    for entry in &pinned {
        assert!(
            !entry.told(&snapshot.settings).to_string().contains(SECRET),
            "{}",
            entry.key()
        );
    }
    assert_eq!(
        AcpProviderEntry::of_key("provider.my-acp.permissions")
            .unwrap()
            .told_default(),
        json!("ask")
    );
    assert_eq!(launch.told_default(), Value::Null);
}

/// What the Log and a debugger are shown of the Settings in force holds no
/// `env` value: only the variables' names.
#[test]
fn no_env_value_is_formatted_for_the_log_or_a_debugger() {
    let (_root, _documents, snapshot) = loaded(&format!(
        r#"{{ "provider": {{ "my-acp": {{ "acp": {{ "command": "my-acp", "env": {{ "TOKEN": "{SECRET}" }} }} }} }} }}"#
    ));
    let debugged = format!("{snapshot:?}");
    assert!(debugged.contains("TOKEN"), "{debugged}");
    assert!(!debugged.contains(SECRET), "{debugged}");
}

/// A definition and the name it goes by land in one write, or, where the
/// document would refuse either, neither does.
#[test]
fn a_definition_and_its_name_land_together_or_not_at_all() {
    let original = "{\n  // Mine.\n}\n";
    let (root, documents, in_force) = loaded(original);
    let launch = AcpProviderPin::Launch(Some(AcpLaunch {
        command: absolute_command().to_owned(),
        args: Vec::new(),
        env: AcpEnv::default(),
    }));
    let refused = documents.mutate_together(
        &[
            SettingMutation::ProviderAcp {
                provider: my_acp(),
                pin: launch.clone(),
            },
            SettingMutation::ProviderAcp {
                provider: my_acp(),
                pin: AcpProviderPin::DisplayName(Some(String::new())),
            },
        ],
        &in_force,
    );
    assert!(
        matches!(refused, Err(SettingsMutationError::Refused { .. })),
        "{refused:?}"
    );
    assert_eq!(document(root.path()), original, "nothing was written");

    let snapshot = documents
        .mutate_together(
            &[
                SettingMutation::ProviderAcp {
                    provider: my_acp(),
                    pin: launch,
                },
                SettingMutation::ProviderAcp {
                    provider: my_acp(),
                    pin: AcpProviderPin::DisplayName(Some("My ACP".to_owned())),
                },
            ],
            &in_force,
        )
        .expect("both land");
    let pinned = snapshot.settings.acp_provider(&my_acp()).expect("pinned");
    assert_eq!(pinned.display_name.as_deref(), Some("My ACP"));
    assert!(pinned.launch.is_some());
    assert_eq!(
        snapshot,
        documents.load(),
        "what is in force is what is read back"
    );
    assert!(document(root.path()).contains("// Mine."));
}
