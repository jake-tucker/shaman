use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use super::{CURATED, Machine, Platform};
use crate::{
    protocol::{AcpLaunch, AcpProviderSettings, EffectiveSettings, ProviderId, ProviderSource},
    provider::{AcpProvider, ProviderRegistry},
};

/// Program names too generic to say what they are, which nothing is found by.
const AMBIGUOUS: &[&str] = &["bob", "pool", "agent", "muse", "nova"];

/// Programs a Native Provider runs on, or ACP adapters of one, which nothing is found by.
const NATIVE: &[&str] = &[
    "codex",
    "claude",
    "copilot",
    "codex-acp",
    "claude-agent-acp",
    "copilot-language-server",
];

/// The ACP Registry's IDs for a Native Provider's ACP adapter, which nothing is found as.
const NATIVE_COUNTERPARTS: &[&str] = &[
    "codex",
    "claude",
    "copilot",
    "codex-acp",
    "claude-acp",
    "github-copilot-cli",
    "github-copilot",
];

/// Writes a program called `name` into `directory`, executable on Unix.
fn install(directory: &Path, name: &str) -> PathBuf {
    fs::create_dir_all(directory).unwrap();
    let path = directory.join(name);
    fs::write(&path, "").unwrap();
    make_executable(&path);
    path
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

/// A Unix `PATH` listing `directories`, as the host joins one.
fn unix_path(directories: &[&Path]) -> OsString {
    std::env::join_paths(directories).unwrap()
}

/// A Windows `PATH` listing `directories`.
fn windows_path(directories: &[&Path]) -> OsString {
    directories
        .iter()
        .map(|directory| directory.display().to_string())
        .collect::<Vec<_>>()
        .join(";")
        .into()
}

fn found(machine: &Machine) -> Vec<(String, PathBuf)> {
    machine
        .detect()
        .into_iter()
        .map(|provider| (provider.id().to_string(), PathBuf::from(provider.command())))
        .collect()
}

fn ids(machine: &Machine) -> Vec<String> {
    found(machine).into_iter().map(|(id, _)| id).collect()
}

fn detected(machine: &Machine, id: &str) -> AcpProvider {
    machine
        .detect()
        .into_iter()
        .find(|provider| provider.id().as_str() == id)
        .unwrap_or_else(|| panic!("{id} is found"))
}

fn args(provider: &AcpProvider) -> Vec<&str> {
    provider
        .args()
        .iter()
        .map(|arg| arg.to_str().unwrap())
        .collect()
}

fn env(provider: &AcpProvider) -> Vec<(&str, &str)> {
    provider
        .env()
        .iter()
        .map(|(name, value)| (name.to_str().unwrap(), value.to_str().unwrap()))
        .collect()
}

#[test]
fn a_machine_with_nothing_installed_offers_nothing() {
    let scratch = tempfile::tempdir().unwrap();
    for platform in [Platform::Unix, Platform::Windows] {
        let machine = Machine::bare(platform)
            .with_path(unix_path(&[scratch.path()]))
            .with_home(scratch.path())
            .with_local_app_data(scratch.path());
        assert!(machine.detect().is_empty());
    }
}

#[test]
fn antigravity_cli_on_path_launches_as_agy_acp_without_its_self_updater() {
    let scratch = tempfile::tempdir().unwrap();
    let bin = scratch.path().join("bin");
    let agy = install(&bin, "agy");
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[&bin]));

    let provider = detected(&machine, "antigravity-cli");
    assert_eq!(provider.source(), ProviderSource::AutoDetected);
    assert_eq!(provider.display_name(), "Antigravity CLI");
    assert_eq!(Path::new(provider.command()), agy);
    assert_eq!(args(&provider), ["acp"]);
    assert_eq!(env(&provider), [("AGY_CLI_DISABLE_AUTO_UPDATE", "true")]);
}

#[test]
fn antigravity_cli_is_found_where_its_installer_puts_it_on_each_platform() {
    let scratch = tempfile::tempdir().unwrap();
    let home = scratch.path().join("home");
    let local_app_data = scratch.path().join("local");
    let unix_agy = install(&home.join(".local").join("bin"), "agy");
    let windows_agy = install(&local_app_data.join("agy").join("bin"), "agy.exe");

    let unix = Machine::bare(Platform::Unix)
        .with_home(&home)
        .with_local_app_data(&local_app_data);
    assert_eq!(found(&unix), [("antigravity-cli".to_owned(), unix_agy)]);

    let windows = Machine::bare(Platform::Windows)
        .with_home(&home)
        .with_local_app_data(&local_app_data);
    assert_eq!(
        found(&windows),
        [("antigravity-cli".to_owned(), windows_agy)]
    );
}

#[test]
fn opencode_is_found_beneath_its_own_and_the_local_bin_directory() {
    for beneath in [&[".opencode", "bin"][..], &[".local", "bin"][..]] {
        let home = tempfile::tempdir().unwrap();
        let directory = beneath
            .iter()
            .fold(home.path().to_path_buf(), |path, part| path.join(part));
        let opencode = install(&directory, "opencode");
        let machine = Machine::bare(Platform::Unix).with_home(home.path());

        let provider = detected(&machine, "opencode");
        assert_eq!(Path::new(provider.command()), opencode);
        assert_eq!(args(&provider), ["acp"]);
    }
}

#[test]
fn path_is_looked_through_before_an_installers_own_directory() {
    let scratch = tempfile::tempdir().unwrap();
    let bin = scratch.path().join("bin");
    let on_path = install(&bin, "opencode");
    install(&scratch.path().join(".opencode").join("bin"), "opencode");
    let machine = Machine::bare(Platform::Unix)
        .with_path(unix_path(&[&bin]))
        .with_home(scratch.path());

    assert_eq!(found(&machine), [("opencode".to_owned(), on_path)]);
}

#[test]
fn every_curated_program_is_found_once_installed_and_launches_as_the_table_says() {
    let scratch = tempfile::tempdir().unwrap();
    let bin = scratch.path().join("bin");
    for curated in CURATED {
        install(&bin, curated.executables[0]);
    }
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[&bin]));

    let launched: Vec<(String, String, Vec<String>)> = machine
        .detect()
        .into_iter()
        .map(|provider| {
            let program = Path::new(provider.command())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let args = args(&provider).into_iter().map(str::to_owned).collect();
            (provider.id().to_string(), program, args)
        })
        .collect();
    let expected: Vec<(String, String, Vec<String>)> = [
        ("amp-acp", "amp-acp", &[][..]),
        ("antigravity-cli", "agy", &["acp"]),
        ("auggie", "auggie", &["--acp"]),
        ("cline", "cline", &["--acp"]),
        ("cursor", "cursor-agent", &["acp"]),
        (
            "factory-droid",
            "droid",
            &["exec", "--output-format", "acp-daemon"],
        ),
        ("gemini", "gemini", &["--acp"]),
        ("goose", "goose", &["acp"]),
        ("kilo", "kilo", &["acp"]),
        ("kimi-code", "kimi", &["acp"]),
        ("kiro", "kiro-cli", &["acp"]),
        ("mistral-vibe", "vibe-acp", &[]),
        ("opencode", "opencode", &["acp"]),
        ("pi-acp", "pi-acp", &[]),
        ("qwen-code", "qwen", &["--acp", "--experimental-skills"]),
        ("stakpak", "stakpak", &["acp"]),
        ("vtcode", "vtcode", &["acp"]),
    ]
    .into_iter()
    .map(|(id, program, args)| {
        (
            id.to_owned(),
            program.to_owned(),
            args.iter().map(|arg| (*arg).to_owned()).collect(),
        )
    })
    .collect();
    assert_eq!(launched, expected);
}

#[test]
fn every_curated_id_may_name_an_acp_provider_and_is_named_once() {
    let mut seen = std::collections::BTreeSet::new();
    for curated in CURATED {
        assert!(
            ProviderId::new(curated.id).may_name_an_acp_provider(),
            "{} may name an ACP Provider",
            curated.id
        );
        assert!(seen.insert(curated.id), "{} is curated once", curated.id);
    }
}

#[test]
fn nothing_is_found_by_an_ambiguous_or_native_program_name() {
    for curated in CURATED {
        for executable in curated.executables {
            assert!(
                !AMBIGUOUS.contains(executable) && !NATIVE.contains(executable),
                "{} is found by {executable}, which says too little or is a Native Provider's",
                curated.id
            );
        }
        assert!(
            !NATIVE_COUNTERPARTS.contains(&curated.id),
            "{} names a Native Provider's counterpart",
            curated.id
        );
    }

    let scratch = tempfile::tempdir().unwrap();
    for name in AMBIGUOUS.iter().chain(NATIVE) {
        install(scratch.path(), name);
    }
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[scratch.path()]));
    assert!(ids(&machine).is_empty(), "found {:?}", ids(&machine));
}

#[test]
fn antigravity_cli_is_kept_apart_from_the_registrys_antigravity_acp() {
    assert!(
        CURATED
            .iter()
            .all(|curated| curated.id != "antigravity-acp")
    );

    let scratch = tempfile::tempdir().unwrap();
    install(scratch.path(), "agy");
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[scratch.path()]));
    let registry = ProviderRegistry::new(Vec::new());
    for provider in machine.detect() {
        registry.offer(provider);
    }
    registry.offer(AcpProvider::new(
        ProviderId::new("antigravity-acp"),
        ProviderSource::Registry,
        "Google Antigravity",
        "agy_acp_server",
    ));

    let hosted: Vec<(String, ProviderSource)> = registry
        .hosted()
        .iter()
        .map(|runtime| (runtime.provider_id().to_string(), runtime.source()))
        .collect();
    assert_eq!(
        hosted,
        [
            ("antigravity-acp".to_owned(), ProviderSource::Registry),
            ("antigravity-cli".to_owned(), ProviderSource::AutoDetected),
        ]
    );
}

#[test]
#[cfg(unix)]
fn a_file_without_an_executable_bit_is_not_found_on_unix() {
    let scratch = tempfile::tempdir().unwrap();
    fs::write(scratch.path().join("gemini"), "").unwrap();
    fs::create_dir(scratch.path().join("goose")).unwrap();
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[scratch.path()]));

    assert!(machine.detect().is_empty());
}

#[test]
fn a_directory_path_names_relative_to_the_server_is_passed_over() {
    let scratch = tempfile::tempdir().unwrap();
    install(scratch.path(), "gemini");
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[Path::new("bin")]));

    assert!(machine.detect().is_empty());
}

#[test]
fn windows_finds_an_npm_shim_through_pathext_and_never_an_extensionless_file() {
    let scratch = tempfile::tempdir().unwrap();
    let shims = scratch.path().join("npm");
    let gemini = install(&shims, "gemini.cmd");
    install(&shims, "qwen");
    install(&shims, "goose.ps1");
    let machine = Machine::bare(Platform::Windows)
        .with_path(windows_path(&[&shims]))
        .with_pathext(".COM;.EXE;.BAT;.CMD;.VBS;.PS1");

    assert_eq!(found(&machine), [("gemini".to_owned(), gemini)]);
}

#[test]
fn windows_takes_each_launchable_extension_pathext_names() {
    for extension in [".exe", ".cmd", ".bat", ".com"] {
        let scratch = tempfile::tempdir().unwrap();
        let goose = install(scratch.path(), &format!("goose{extension}"));
        let machine = Machine::bare(Platform::Windows)
            .with_path(windows_path(&[scratch.path()]))
            .with_pathext(".COM;.EXE;.BAT;.CMD");

        assert_eq!(
            found(&machine),
            [("goose".to_owned(), goose)],
            "{extension}"
        );
    }
}

#[test]
fn windows_finds_a_shim_in_an_earlier_path_directory_before_an_exe_in_a_later_one() {
    let scratch = tempfile::tempdir().unwrap();
    let npm = scratch.path().join("npm");
    let programs = scratch.path().join("programs");
    let shim = install(&npm, "opencode.cmd");
    install(&programs, "opencode.exe");
    let machine = Machine::bare(Platform::Windows)
        .with_path(windows_path(&[&npm, &programs]))
        .with_pathext(".EXE;.CMD");

    assert_eq!(found(&machine), [("opencode".to_owned(), shim)]);
}

#[test]
fn a_program_found_is_never_run() {
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("ran");
    let bin = scratch.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    // Each records that it ran, were it ever run.
    let unix = bin.join("goose");
    fs::write(&unix, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    make_executable(&unix);
    fs::write(
        bin.join("goose.cmd"),
        format!("@echo off\r\ntype nul > \"{}\"\r\n", marker.display()),
    )
    .unwrap();

    for machine in [
        Machine::bare(Platform::Unix).with_path(unix_path(&[&bin])),
        Machine::bare(Platform::Windows)
            .with_path(windows_path(&[&bin]))
            .with_pathext(".CMD"),
    ] {
        let registry = ProviderRegistry::new(Vec::new());
        let detected = machine.detect();
        assert_eq!(detected.len(), 1);
        for provider in detected {
            registry.offer(provider);
        }
        assert!(registry.runtime(&ProviderId::new("goose")).is_some());
    }
    assert!(!marker.exists(), "finding a program never runs it");
}

#[test]
fn a_provider_found_is_off_until_the_user_turns_it_on() {
    let scratch = tempfile::tempdir().unwrap();
    install(scratch.path(), "opencode");
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[scratch.path()]));
    let registry = ProviderRegistry::new(Vec::new());
    for provider in machine.detect() {
        registry.offer(provider);
    }
    let opencode = ProviderId::new("opencode");
    let runtime = registry.runtime(&opencode).expect("opencode is hosted");

    assert!(!runtime.is_enabled(&EffectiveSettings::default()));

    let mut settings = EffectiveSettings::default();
    settings.provider.acp.insert(
        opencode,
        AcpProviderSettings {
            enabled: Some(true),
            ..Default::default()
        },
    );
    assert!(runtime.is_enabled(&settings));
}

#[test]
fn a_definition_by_hand_and_an_install_each_shadow_what_was_found() {
    let scratch = tempfile::tempdir().unwrap();
    install(scratch.path(), "gemini");
    let machine = Machine::bare(Platform::Unix).with_path(unix_path(&[scratch.path()]));
    let registry = ProviderRegistry::new(Vec::new());
    for provider in machine.detect() {
        registry.offer(provider);
    }
    let gemini = ProviderId::new("gemini");
    let source = |registry: &ProviderRegistry| registry.runtime(&gemini).unwrap().source();
    assert_eq!(source(&registry), ProviderSource::AutoDetected);

    registry.offer(AcpProvider::new(
        gemini.clone(),
        ProviderSource::Registry,
        "Gemini CLI",
        "npx",
    ));
    assert_eq!(source(&registry), ProviderSource::Registry);

    let mut settings = EffectiveSettings::default();
    settings.provider.acp.insert(
        gemini.clone(),
        AcpProviderSettings {
            launch: Some(AcpLaunch {
                command: "gemini-by-hand".to_owned(),
                args: vec!["--acp".to_owned()],
                env: Default::default(),
            }),
            ..Default::default()
        },
    );
    registry.adopt_settings(&settings, None);
    assert_eq!(source(&registry), ProviderSource::Manual);

    registry.adopt_settings(&EffectiveSettings::default(), None);
    registry.withdraw(ProviderSource::Registry, &gemini);
    assert_eq!(source(&registry), ProviderSource::AutoDetected);
}
