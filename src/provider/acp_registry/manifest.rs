//! The ACP Registry's manifest, `registry.json`, read permissively: a field Shaman does not
//! know is passed over, since the live manifest already carries fields its own schema forbids
//! (`extensions`), and an entry Shaman cannot read is passed over alone rather than costing the
//! rest. What a channel launches, what it may set in the environment, and which entries the
//! catalog hides are decided here.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::protocol::{AcpChannel, ProviderId};

/// The ACP Registry IDs of the ACP adapters of the Native Providers, which Shaman hosts itself.
const NATIVE_COUNTERPART_IDS: [&str; 4] = [
    "codex-acp",
    "claude-acp",
    "github-copilot-cli",
    "github-copilot",
];

/// The packages of those adapters, unversioned, so a renamed or aliased entry is hidden too.
const NATIVE_COUNTERPART_PACKAGES: [&str; 4] = [
    "@agentclientprotocol/codex-acp",
    "@agentclientprotocol/claude-agent-acp",
    "@github/copilot",
    "@github/copilot-language-server",
];

/// The repositories of those adapters, as [`repository_key`] spells them.
const NATIVE_COUNTERPART_REPOSITORIES: [&str; 4] = [
    "github.com/agentclientprotocol/codex-acp",
    "github.com/agentclientprotocol/claude-agent-acp",
    "github.com/github/copilot-cli",
    "github.com/github/copilot-language-server-release",
];

/// The ACP Registry's compatibility aliases of entries since renamed, which it keeps so
/// a client that saved the old ID still finds it.
const LEGACY_ALIAS_IDS: [&str; 1] = ["opencode-v2"];

/// The suffix the ACP Registry gives the name of a compatibility alias.
const LEGACY_ALIAS_SUFFIX: &str = "(legacy ID)";

/// Environment variables no ACP Registry entry may set: what the ACP Registry's own runner
/// strips (`AGENT_ENV_RESERVED_NAMES` in `registry_utils.py`), and beside it the proxy
/// variables, the Windows profile directories, the CA bundles, and the startup hooks of the
/// shells and of the Java, Ruby and Perl runtimes. Each would let a manifest redirect the
/// process's plumbing, its credentials, or where it fetches packages from. Matched whatever
/// their case.
const RESERVED_ENV_NAMES: &[&str] = &[
    "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
    "ACTIONS_ID_TOKEN_REQUEST_URL",
    "ALL_PROXY",
    "APPDATA",
    "BASH_ENV",
    "CI",
    "COMSPEC",
    "CURL_CA_BUNDLE",
    "DYLD_INSERT_LIBRARIES",
    "ENV",
    "GITHUB_ACTION",
    "GITHUB_ACTIONS",
    "GITHUB_ACTOR",
    "GITHUB_API_URL",
    "GITHUB_ENV",
    "GITHUB_EVENT_NAME",
    "GITHUB_EVENT_PATH",
    "GITHUB_GRAPHQL_URL",
    "GITHUB_JOB",
    "GITHUB_OUTPUT",
    "GITHUB_PATH",
    "GITHUB_REF",
    "GITHUB_REPOSITORY",
    "GITHUB_RUN_ID",
    "GITHUB_SERVER_URL",
    "GITHUB_SHA",
    "GITHUB_STEP_SUMMARY",
    "GITHUB_TOKEN",
    "GITHUB_WORKFLOW",
    "GITHUB_WORKSPACE",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "JAVA_TOOL_OPTIONS",
    "LD_PRELOAD",
    "LOCALAPPDATA",
    "NODE_EXTRA_CA_CERTS",
    "NODE_OPTIONS",
    "NO_PROXY",
    "NPM_CONFIG_CACHE",
    "NPM_CONFIG_USERCONFIG",
    "NPM_TOKEN",
    "PATH",
    "PATHEXT",
    "PERL5OPT",
    "PIP_INDEX_URL",
    "PIP_TRUSTED_HOST",
    "REQUESTS_CA_BUNDLE",
    "RUBYOPT",
    "RUNNER_TEMP",
    "RUNNER_TOOL_CACHE",
    "RUNNER_WORKSPACE",
    "SHELL",
    "SSL_CERT_DIR",
    "SSL_CERT_FILE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "USERPROFILE",
    "UV_CACHE_DIR",
    "UV_INDEX_URL",
    "WINDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "ZDOTDIR",
];

/// The prefixes of environment variables no ACP Registry entry may set: those
/// `AGENT_ENV_RESERVED_PREFIXES` in `registry_utils.py` names, with every Python variable
/// (`PYTHON`, which takes in `PYTHONPATH` and `PYTHONSTARTUP`), Git's, the CA bundle's, and
/// those of the Bun, Yarn and pnpm package managers beside them.
const RESERVED_ENV_PREFIXES: &[&str] = &[
    "ACTIONS_",
    "AWS_",
    "AZURE_",
    "BUN_",
    "DYLD_",
    "GCLOUD_",
    "GITHUB_",
    "GIT_",
    "GOOGLE_",
    "LD_",
    "NODE_",
    "NPM_",
    "PIP_",
    "PNPM_",
    "PYTHON",
    "RUNNER_",
    "SSH_",
    "SSL_CERT_",
    "UV_",
    "XDG_",
    "YARN_",
];

/// The ACP Registry's manifest: every entry Shaman could read.
#[derive(Clone, Debug, Default)]
pub(crate) struct Manifest {
    pub(crate) entries: Vec<Entry>,
}

impl Manifest {
    /// The manifest `value` holds, or `None` where it is no manifest at all: not an object
    /// with an `agents` array. An entry that cannot be read, or whose ID no ACP Provider may
    /// take, is passed over, and so is a second entry under one ID.
    pub(crate) fn read(value: &Value) -> Option<Self> {
        // The manifest's own key for its entries.
        let listed = value.as_object()?.get("agents")?.as_array()?;
        let mut entries: Vec<Entry> = Vec::with_capacity(listed.len());
        for listing in listed {
            let entry = match Entry::deserialize(listing) {
                Ok(entry) => entry,
                Err(error) => {
                    tracing::debug!(
                        "passed over an ACP Registry entry Shaman cannot read: {error}"
                    );
                    continue;
                }
            };
            if !entry.id().may_name_an_acp_provider() {
                tracing::debug!(id = entry.id, "passed over an ACP Registry entry's ID");
                continue;
            }
            if entries.iter().any(|seen| seen.id == entry.id) {
                continue;
            }
            entries.push(entry);
        }
        Some(Self { entries })
    }

    pub(crate) fn entry(&self, id: &ProviderId) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id.as_str())
    }
}

/// One Provider the ACP Registry offers.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Entry {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    #[serde(default)]
    pub(crate) description: String,
    #[serde(default)]
    pub(crate) repository: Option<String>,
    #[serde(default)]
    pub(crate) website: Option<String>,
    #[serde(default)]
    pub(crate) distribution: Distribution,
}

/// The channels an entry may be installed through.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct Distribution {
    /// A build for each platform, keyed as `darwin-aarch64` or `linux-x86_64-musl`. A build
    /// Shaman cannot read is passed over alone, leaving the entry's others.
    #[serde(default, deserialize_with = "readable_targets")]
    pub(crate) binary: BTreeMap<String, BinaryTarget>,
    #[serde(default)]
    pub(crate) npx: Option<Package>,
    #[serde(default)]
    pub(crate) uvx: Option<Package>,
}

/// Every build in `binary` Shaman can read.
fn readable_targets<'de, D>(deserializer: D) -> Result<BTreeMap<String, BinaryTarget>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let listed = BTreeMap::<String, Value>::deserialize(deserializer)?;
    Ok(listed
        .into_iter()
        .filter_map(
            |(platform, target)| match BinaryTarget::deserialize(target) {
                Ok(target) => Some((platform, target)),
                Err(error) => {
                    tracing::debug!(
                        platform,
                        "passed over an ACP Registry build Shaman cannot read: {error}"
                    );
                    None
                }
            },
        )
        .collect())
}

/// One platform's build of a `binary` entry.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct BinaryTarget {
    /// Where the archive, or the executable itself, is downloaded from.
    pub(crate) archive: String,
    /// The executable within it, relative to where it is unpacked.
    pub(crate) cmd: String,
    /// The archive's SHA-256, in hex, where the ACP Registry publishes one.
    #[serde(default)]
    pub(crate) sha256: Option<String>,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
}

/// An `npx` or `uvx` entry: the package, its version pinned, and how it is run.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Package {
    pub(crate) package: String,
    #[serde(default)]
    pub(crate) args: Vec<String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
}

impl Package {
    /// The package spec, where it is one `channel`'s toolchain runs as a package and could
    /// never be read as an option of its own: no leading `-`, and only what an npm or a PyPI
    /// spec is spelled with.
    pub(crate) fn spec(&self, channel: AcpChannel) -> Option<&str> {
        let spec = self.package.as_str();
        let allowed = |character: char| {
            character.is_ascii_alphanumeric()
                || match channel {
                    AcpChannel::Npx => "@/._~+-".contains(character),
                    AcpChannel::Uvx => "@._~+-=<>!,[]".contains(character),
                    AcpChannel::Binary => false,
                }
        };
        (!spec.is_empty() && !spec.starts_with('-') && spec.chars().all(allowed)).then_some(spec)
    }
}

impl Entry {
    pub(crate) fn id(&self) -> ProviderId {
        ProviderId::new(self.id.clone())
    }

    /// Whether this is the ACP adapter of a Native Provider, which the catalog hides: by its
    /// ID, and in depth by its package or its repository, so a renamed or aliased adapter is
    /// hidden too. One may still be defined by hand under an ID of the user's own.
    pub(crate) fn counterpart_of_a_native_provider(&self) -> bool {
        if NATIVE_COUNTERPART_IDS.contains(&self.id.as_str()) {
            return true;
        }
        let packages = [&self.distribution.npx, &self.distribution.uvx];
        if packages.into_iter().flatten().any(|package| {
            NATIVE_COUNTERPART_PACKAGES.contains(&unversioned_package(&package.package))
        }) {
            return true;
        }
        self.repository.as_deref().is_some_and(|repository| {
            NATIVE_COUNTERPART_REPOSITORIES.contains(&repository_key(repository).as_str())
        })
    }

    /// Whether this is a compatibility alias the ACP Registry keeps of an entry since renamed,
    /// which the catalog hides unless it is the one installed.
    pub(crate) fn legacy_alias(&self) -> bool {
        LEGACY_ALIAS_IDS.contains(&self.id.as_str())
            || self.name.trim_end().ends_with(LEGACY_ALIAS_SUFFIX)
    }

    /// The build of this entry `platform` runs, where there is one.
    pub(crate) fn binary_for(&self, platform: Option<Platform>) -> Option<&BinaryTarget> {
        self.distribution.binary.get(&platform?.target_key())
    }

    /// Every channel this entry may be installed through on `platform`, most preferred first.
    pub(crate) fn available_channels(&self, platform: Option<Platform>) -> Vec<AcpChannel> {
        AcpChannel::ALL
            .into_iter()
            .filter(|channel| match channel {
                AcpChannel::Binary => self.binary_for(platform).is_some(),
                AcpChannel::Npx => self.distribution.npx.is_some(),
                AcpChannel::Uvx => self.distribution.uvx.is_some(),
            })
            .collect()
    }
}

/// `package` with the version it pins taken off: `@google/gemini-cli@0.71.1` is
/// `@google/gemini-cli`, and `fast-agent-acp==0.10.66` is `fast-agent-acp`.
fn unversioned_package(package: &str) -> &str {
    let package = package.trim();
    let package = package.split("==").next().unwrap_or(package);
    // A scoped package's own name begins with `@`, so the version's is the next one.
    let search_from = usize::from(package.starts_with('@'));
    match package[search_from..].find('@') {
        Some(at) => &package[..search_from + at],
        None => package,
    }
}

/// A repository URL spelled so two spellings of one repository match: lowercase, with no
/// scheme, no `www.`, no trailing `/` and no `.git`.
fn repository_key(repository: &str) -> String {
    let lowered = repository.trim().to_ascii_lowercase();
    let without_scheme = lowered
        .split_once("://")
        .map_or(lowered.as_str(), |(_, rest)| rest);
    let without_www = without_scheme
        .strip_prefix("www.")
        .unwrap_or(without_scheme);
    let trimmed = without_www.trim_end_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed).to_owned()
}

/// What of an ACP Registry entry's `env` a Provider is launched with: every variable but one whose
/// name is malformed, or reserved as [`RESERVED_ENV_NAMES`] and [`RESERVED_ENV_PREFIXES`] name
/// them, and none whose value holds a NUL.
pub(crate) fn sanitized_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.iter()
        .filter(|(name, value)| {
            let well_formed = !name.trim().is_empty()
                && !name.contains(['=', '\0', '\r', '\n'])
                && !value.contains('\0');
            well_formed && !reserved_env_name(name)
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

fn reserved_env_name(name: &str) -> bool {
    let normalized = name.trim().to_ascii_uppercase();
    RESERVED_ENV_NAMES.contains(&normalized.as_str())
        || RESERVED_ENV_PREFIXES
            .iter()
            .any(|prefix| normalized.starts_with(prefix))
}

/// The operating system a `binary` build is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Os {
    Darwin,
    Linux,
    Windows,
}

/// The processor a `binary` build is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Arch {
    Aarch64,
    X86_64,
}

/// A platform a `binary` build may be for, as the ACP Registry keys them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Platform {
    pub(crate) os: Os,
    pub(crate) arch: Arch,
    /// Whether this Linux links against musl rather than glibc.
    pub(crate) musl: bool,
}

impl Platform {
    /// The platform this Server was built for, where the ACP Registry keys builds for it.
    pub(crate) fn current() -> Option<Self> {
        let os = if cfg!(target_os = "macos") {
            Os::Darwin
        } else if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else {
            return None;
        };
        let arch = if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else {
            return None;
        };
        Some(Self {
            os,
            arch,
            musl: cfg!(target_env = "musl"),
        })
    }

    /// The key of the build this platform runs. A musl Linux runs a `-musl` build alone and a
    /// glibc Linux an unsuffixed one alone, so neither falls back to the other's: where the
    /// one it runs is missing, the next channel is installed instead.
    pub(crate) fn target_key(self) -> String {
        let os = match self.os {
            Os::Darwin => "darwin",
            Os::Linux => "linux",
            Os::Windows => "windows",
        };
        let arch = match self.arch {
            Arch::Aarch64 => "aarch64",
            Arch::X86_64 => "x86_64",
        };
        let plain = format!("{os}-{arch}");
        if self.os == Os::Linux && self.musl {
            format!("{plain}-musl")
        } else {
            plain
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::{Arch, Manifest, Os, Platform, sanitized_env, unversioned_package};
    use crate::protocol::AcpChannel;

    const LINUX_GLIBC: Platform = Platform {
        os: Os::Linux,
        arch: Arch::X86_64,
        musl: false,
    };
    const LINUX_MUSL: Platform = Platform {
        musl: true,
        ..LINUX_GLIBC
    };

    fn manifest(entries: serde_json::Value) -> Manifest {
        Manifest::read(&json!({ "version": "1.0.0", "agents": entries, "extensions": [] }))
            .expect("a manifest")
    }

    fn binary(keys: &[&str]) -> serde_json::Value {
        let targets = keys
            .iter()
            .map(|key| {
                (
                    (*key).to_owned(),
                    json!({ "archive": format!("https://example.test/{key}.tar.gz"), "cmd": "./x" }),
                )
            })
            .collect::<serde_json::Map<_, _>>();
        json!({ "binary": targets })
    }

    #[test]
    fn unknown_fields_and_unreadable_entries_are_passed_over_alone() {
        let read = manifest(json!([
            { "id": "opencode", "name": "OpenCode", "version": "2.4.3", "description": "d",
              "license_url": "https://x", "icon": "https://x.svg", "future": { "a": 1 },
              "distribution": { "npx": { "package": "opencode@2.4.3" }, "wasm": {} } },
            { "id": "broken", "name": 7 },
            { "id": "Not_An_Id", "name": "n", "version": "1.0.0" },
            { "id": "opencode", "name": "Second", "version": "9.9.9" },
        ]));
        let ids = read
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["opencode"]);
        assert_eq!(read.entries[0].name, "OpenCode");
        assert!(Manifest::read(&json!({ "agents": "no" })).is_none());
        assert!(Manifest::read(&json!([])).is_none());
    }

    #[test]
    fn native_counterparts_are_known_by_id_package_or_repository() {
        let read = manifest(json!([
            { "id": "codex-acp", "name": "Codex", "version": "1.0.0" },
            { "id": "github-copilot", "name": "Copilot", "version": "1.0.0" },
            { "id": "renamed-claude", "name": "Claude", "version": "1.0.0",
              "distribution": { "npx": { "package": "@agentclientprotocol/claude-agent-acp@0.113.0" } } },
            { "id": "mirror", "name": "Mirror", "version": "1.0.0",
              "repository": "HTTPS://www.GitHub.com/github/copilot-cli.git/" },
            { "id": "gemini", "name": "Gemini CLI", "version": "0.71.1",
              "repository": "https://github.com/google-gemini/gemini-cli",
              "distribution": { "npx": { "package": "@google/gemini-cli@0.71.1" } } },
        ]));
        let hidden = read
            .entries
            .iter()
            .filter(|entry| entry.counterpart_of_a_native_provider())
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            hidden,
            ["codex-acp", "github-copilot", "renamed-claude", "mirror"]
        );
    }

    #[test]
    fn a_legacy_alias_is_known_by_id_or_by_name() {
        let read = manifest(json!([
            { "id": "opencode-v2", "name": "OpenCode", "version": "1.0.0" },
            { "id": "kimi", "name": "Kimi (legacy ID)", "version": "1.0.0" },
            { "id": "opencode", "name": "OpenCode", "version": "1.0.0" },
        ]));
        let aliases = read
            .entries
            .iter()
            .map(|entry| entry.legacy_alias())
            .collect::<Vec<_>>();
        assert_eq!(aliases, [true, true, false]);
    }

    #[test]
    fn neither_linux_falls_back_to_the_others_build() {
        let read = manifest(json!([
            { "id": "glibc-only", "name": "g", "version": "1.0.0", "distribution": binary(&["linux-x86_64"]) },
            { "id": "musl-only", "name": "m", "version": "1.0.0", "distribution": binary(&["linux-x86_64-musl"]) },
            { "id": "both", "name": "b", "version": "1.0.0",
              "distribution": binary(&["linux-x86_64", "linux-x86_64-musl"]) },
        ]));
        let channels = |platform| {
            read.entries
                .iter()
                .map(|entry| entry.available_channels(Some(platform)))
                .collect::<Vec<_>>()
        };
        let binary = vec![AcpChannel::Binary];
        assert_eq!(
            channels(LINUX_MUSL),
            [vec![], binary.clone(), binary.clone()]
        );
        assert_eq!(channels(LINUX_GLIBC), [binary.clone(), vec![], binary]);
        let both = &read.entries[2];
        assert!(
            both.binary_for(Some(LINUX_MUSL))
                .unwrap()
                .archive
                .contains("musl")
        );
        assert!(
            !both
                .binary_for(Some(LINUX_GLIBC))
                .unwrap()
                .archive
                .contains("musl")
        );
    }

    #[test]
    fn a_build_shaman_cannot_read_is_passed_over_alone() {
        let read = manifest(json!([
            { "id": "partial", "name": "p", "version": "1.0.0", "distribution": { "binary": {
                "linux-x86_64": { "archive": "https://example.test/a.tar.gz", "cmd": "./a" },
                "darwin-aarch64": { "archive": 7 },
            } } },
        ]));
        assert_eq!(
            read.entries[0].available_channels(Some(LINUX_GLIBC)),
            [AcpChannel::Binary]
        );
        assert_eq!(read.entries[0].distribution.binary.len(), 1);
    }

    #[test]
    fn a_package_spec_could_never_be_read_as_an_option() {
        let package = |spec: &str| super::Package {
            package: spec.to_owned(),
            args: Vec::new(),
            env: BTreeMap::new(),
        };
        for spec in ["@google/gemini-cli@0.71.1", "opencode-ai@2.4.3"] {
            assert_eq!(package(spec).spec(AcpChannel::Npx), Some(spec), "{spec}");
        }
        for spec in [
            "fast-agent-acp==0.10.66",
            "minion-code@0.1.44",
            "pkg[extra]>=1,<2",
        ] {
            assert_eq!(package(spec).spec(AcpChannel::Uvx), Some(spec), "{spec}");
        }
        for spec in [
            "--registry=https://evil",
            "-y",
            "",
            "a b",
            "a;b",
            "$(x)",
            "pkg==1",
        ] {
            assert_eq!(package(spec).spec(AcpChannel::Npx), None, "{spec}");
        }
        for spec in ["--index-url=https://evil", "-x", "a b", "a`b`"] {
            assert_eq!(package(spec).spec(AcpChannel::Uvx), None, "{spec}");
        }
    }

    #[test]
    fn channels_are_offered_binary_then_npx_then_uvx() {
        let mut distribution = binary(&["darwin-aarch64"]);
        distribution["npx"] = json!({ "package": "a@1.0.0" });
        distribution["uvx"] = json!({ "package": "a==1.0.0" });
        let read = manifest(json!([
            { "id": "a", "name": "A", "version": "1.0.0", "distribution": distribution },
        ]));
        let mac = Platform {
            os: Os::Darwin,
            arch: Arch::Aarch64,
            musl: false,
        };
        let entry = &read.entries[0];
        assert_eq!(
            entry.available_channels(Some(mac)),
            [AcpChannel::Binary, AcpChannel::Npx, AcpChannel::Uvx]
        );
        assert_eq!(
            entry.available_channels(Some(LINUX_GLIBC)),
            [AcpChannel::Npx, AcpChannel::Uvx]
        );
        assert_eq!(
            entry.available_channels(None),
            [AcpChannel::Npx, AcpChannel::Uvx]
        );
    }

    #[test]
    fn a_registry_env_loses_every_reserved_or_malformed_variable() {
        let env = [
            ("PATH", "/evil"),
            ("path", "/evil"),
            ("LD_PRELOAD", "x.so"),
            ("DYLD_LIBRARY_PATH", "x"),
            ("NODE_OPTIONS", "--require x"),
            ("npm_config_registry", "https://evil"),
            ("PYTHONPATH", "x"),
            ("PYTHONUSERBASE", "x"),
            ("PYTHONBREAKPOINT", "x"),
            ("GIT_SSH_COMMAND", "x"),
            ("ENV", "x"),
            ("ZDOTDIR", "x"),
            ("CURL_CA_BUNDLE", "x"),
            ("JAVA_TOOL_OPTIONS", "x"),
            ("RUBYOPT", "x"),
            ("PERL5OPT", "x"),
            ("BUN_INSTALL", "x"),
            ("YARN_REGISTRY", "x"),
            ("PNPM_HOME", "x"),
            ("HOMEDRIVE", "x"),
            ("HOMEPATH", "x"),
            ("UV_INDEX_URL", "x"),
            ("SSL_CERT_FILE", "x"),
            ("HTTPS_PROXY", "x"),
            ("http_proxy", "x"),
            ("SSH_AUTH_SOCK", "x"),
            ("HOME", "x"),
            ("GITHUB_TOKEN", "x"),
            ("AWS_SECRET_ACCESS_KEY", "x"),
            ("A=B", "x"),
            ("", "x"),
            ("NUL_VALUE", "a\0b"),
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
            ("OPENCODE_EXPERIMENTAL", "1"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect::<BTreeMap<_, _>>();
        let kept = sanitized_env(&env);
        assert_eq!(
            kept.keys().map(String::as_str).collect::<Vec<_>>(),
            ["AGY_CLI_DISABLE_AUTO_UPDATE", "OPENCODE_EXPERIMENTAL"]
        );
    }

    #[test]
    fn a_package_is_known_without_its_pinned_version() {
        assert_eq!(
            unversioned_package("@github/copilot@1.0.117"),
            "@github/copilot"
        );
        assert_eq!(unversioned_package("@github/copilot"), "@github/copilot");
        assert_eq!(unversioned_package("opencode@2.4.3"), "opencode");
        assert_eq!(
            unversioned_package("fast-agent-acp==0.10.66"),
            "fast-agent-acp"
        );
    }
}
