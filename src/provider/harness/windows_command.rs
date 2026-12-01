//! Finding a harness executable named as a Windows shell would take it.
//!
//! Windows launches a process by the file it names, and finds a bare name on `PATH` only as an
//! `.exe`. A CLI installed by a Node.js or Python package manager is often no `.exe` at all but a
//! `.cmd` shim beside one — `npx.cmd`, `gemini.cmd` — which a shell finds through `PATHEXT` and a
//! launch by bare name never does. So a bare or extensionless name is resolved here, against `PATH`
//! and `PATHEXT` as a shell would, before it is launched. Every harness is found this way, Native
//! ones included, so a bare `claude` an npm install left as `claude.cmd` in an earlier `PATH`
//! directory launches ahead of a `claude.exe` in a later one. An app execution alias is passed
//! over for a file later on `PATH`, since the one sharing Copilot CLI's name cannot be launched,
//! and so is a batch file for a launch whose arguments it could not be handed.
//!
//! A batch shim runs under `cmd.exe`, which ends its command line at a line break: whatever
//! followed one would be read as another command. A launch handing a shim an argument holding one
//! is refused rather than letting the shim run part of it. An `.exe` is handed its arguments
//! whole, line breaks included, so nothing is refused of one.
//!
//! The lookup is plain string work over what it is given, so it is exercised on every platform,
//! and only a launch on Windows applies it.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

/// The extensions of files Windows launches directly or through `cmd.exe`, lowercase. Whatever
/// else `PATHEXT` names — `.vbs`, `.ps1` — needs a host of its own and is never launched here.
const LAUNCHABLE_EXTENSIONS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The extensions of the files `cmd.exe` runs, which cannot be handed a line break.
const BATCH_EXTENSIONS: [&str; 2] = [".bat", ".cmd"];

/// What the child a launch starts would find a program by: the variables of its environment
/// that a Windows lookup reads.
pub(super) struct Lookup {
    path: Option<OsString>,
    pathext: Option<OsString>,
    /// Where Windows keeps app execution aliases, which a lookup passes over for a launchable
    /// file found later on `PATH`.
    windows_apps: Option<PathBuf>,
}

impl Lookup {
    /// The lookup a child launched with `env` over the environment it inherits — as `inherited`
    /// reads it — would make; see [`child_variable`].
    pub(super) fn for_child(
        env: &[(OsString, OsString)],
        inherited: impl Fn(&str) -> Option<OsString>,
    ) -> Self {
        let variable = |name: &str| child_variable(env, name, &inherited);
        Self {
            path: variable("PATH"),
            pathext: variable("PATHEXT"),
            windows_apps: variable("LOCALAPPDATA").map(|local| windows_apps(Path::new(&local))),
        }
    }
}

/// The value the variable `name` takes in a child launched with `env` over the environment it
/// inherits, which `inherited` reads: the last of `env`'s settings of it, named in any case as
/// Windows names variables, and otherwise the inherited one.
pub(super) fn child_variable(
    env: &[(OsString, OsString)],
    name: &str,
    inherited: impl Fn(&str) -> Option<OsString>,
) -> Option<OsString> {
    env.iter()
        .rev()
        .find(|(variable, _)| variable.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.clone())
        .or_else(|| inherited(name))
}

/// What `program` launches as when handed `args`, given what `lookup` holds of the child's
/// environment: a name already carrying a launchable extension is found on `PATH` as it is, and
/// any other is tried with each extension `PATHEXT` names in its order, in each `PATH` directory
/// in turn, so a `.cmd` shim in an earlier directory is chosen over an `.exe` in a later one, as a
/// shell would choose. A name with a directory of its own is looked for there alone.
///
/// Two kinds of file found are passed over for one found later, and launch only where nothing
/// else answers:
/// - one in the app execution alias directory: the Microsoft Store's consumer Copilot app
///   publishes a `copilot.exe` alias there, under the same name as GitHub Copilot CLI, and
///   launching that alias as a child fails with `APPMODEL_ERROR_NO_PACKAGE` even with a working
///   CLI later on `PATH`;
/// - a batch file, where `args` hold a line break it cannot be handed, so a Native CLI whose
///   npm shim comes first still launches as the `.exe` installed after it, with its multi-line
///   arguments whole. Found alone it is refused; see [`refuse_line_breaks_for_batch`].
///
/// A name nothing answers to is handed back as it came, so the launch fails as not found, as it
/// would have.
pub(super) fn resolve(program: &OsStr, args: &[OsString], lookup: &Lookup) -> OsString {
    let Some(name) = program.to_str() else {
        return program.to_owned();
    };
    let directories = (!has_directory(name)).then(|| {
        lookup
            .path
            .as_deref()
            .map(path_directories)
            .unwrap_or_default()
    });
    first_launchable(
        name,
        directories.as_deref(),
        lookup.pathext.as_deref(),
        lookup.windows_apps.as_deref(),
        breaks_a_line(args),
    )
    .map_or_else(|| program.to_owned(), PathBuf::into_os_string)
}

/// The first file a Windows shell would run for the bare `name`, looking through each of
/// `directories` in turn with each extension `pathext` names, as [`resolve`] looks through `PATH`,
/// and passing over an app execution alias beneath `local_app_data` as it does; none where nothing
/// answers. Looks at files alone and launches nothing, so it finds a Provider on a machine without
/// starting it.
pub(crate) fn find_launchable(
    name: &str,
    directories: &[PathBuf],
    pathext: Option<&OsStr>,
    local_app_data: Option<&Path>,
) -> Option<PathBuf> {
    let windows_apps = local_app_data.map(windows_apps);
    first_launchable(
        name,
        Some(directories),
        pathext,
        windows_apps.as_deref(),
        false,
    )
}

/// Where Windows keeps app execution aliases, beneath `local_app_data`.
fn windows_apps(local_app_data: &Path) -> PathBuf {
    local_app_data.join("Microsoft").join("WindowsApps")
}

/// The file `name` launches as, tried with each extension `pathext` names in each of `directories`
/// in turn, or where `name` is, where no directories are given. A file in `windows_apps`, or a
/// batch file where an argument `breaks_a_line`, is passed over for one found later, and chosen
/// only where nothing else answers; see [`resolve`].
fn first_launchable(
    name: &str,
    directories: Option<&[PathBuf]>,
    pathext: Option<&OsStr>,
    windows_apps: Option<&Path>,
    breaks_a_line: bool,
) -> Option<PathBuf> {
    let names = candidate_names(name, pathext);
    let candidates: Vec<PathBuf> = match directories {
        None => names.into_iter().map(PathBuf::from).collect(),
        Some(directories) => directories
            .iter()
            .flat_map(|directory| names.iter().map(move |name| directory.join(name)))
            .collect(),
    };
    let passed_over = |candidate: &Path| {
        let aliased = windows_apps.is_some_and(|windows_apps| {
            candidate
                .parent()
                .is_some_and(|parent| same_windows_path(parent, windows_apps))
        });
        aliased || (breaks_a_line && is_batch(candidate.as_os_str()))
    };
    let mut found = candidates
        .into_iter()
        .filter(|candidate| candidate.is_file());
    let first = found.next()?;
    if passed_over(&first) {
        return Some(
            found
                .find(|candidate| !passed_over(candidate))
                .unwrap_or(first),
        );
    }
    Some(first)
}

/// The directories the Windows `PATH` value `path` lists, as Windows reads it: separated by `;`,
/// with a `"` around any part of an entry keeping a `;` within it. Empty entries name nothing.
#[cfg(windows)]
pub(crate) fn path_directories(path: &OsStr) -> Vec<PathBuf> {
    std::env::split_paths(path)
        .filter(|directory| !directory.as_os_str().is_empty())
        .collect()
}

/// The directories the Windows `PATH` value `path` lists, as Windows reads it, for a test of a
/// Windows machine on another platform, whose own `split_paths` reads its own `PATH`.
#[cfg(not(windows))]
pub(crate) fn path_directories(path: &OsStr) -> Vec<PathBuf> {
    split_windows_path(&path.to_string_lossy())
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

/// Whether `left` and `right` name one directory, as Windows compares names: whatever their case,
/// and whatever separator ends them.
fn same_windows_path(left: &Path, right: &Path) -> bool {
    let trimmed = |path: &Path| {
        path.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_owned()
    };
    trimmed(left).eq_ignore_ascii_case(&trimmed(right))
}

/// Refuses `args` for `program` where `program` is a batch shim and an argument holds a line
/// break, answering what is refused.
pub(super) fn refuse_line_breaks_for_batch(
    program: &OsStr,
    args: &[OsString],
) -> Result<(), &'static str> {
    if is_batch(program) && breaks_a_line(args) {
        return Err("an argument holds a line break, which a Windows batch file cannot be handed");
    }
    Ok(())
}

/// Whether `program` is a batch file, which `cmd.exe` runs.
fn is_batch(program: &OsStr) -> bool {
    program
        .to_str()
        .and_then(launchable_extension)
        .is_some_and(|extension| BATCH_EXTENSIONS.contains(&extension.as_str()))
}

/// Whether any of `args` holds a line break.
fn breaks_a_line(args: &[OsString]) -> bool {
    args.iter().any(|arg| {
        arg.as_encoded_bytes()
            .iter()
            .any(|byte| matches!(byte, b'\r' | b'\n'))
    })
}

/// Whether `name` names a directory of its own, rather than a file for `PATH` to find.
fn has_directory(name: &str) -> bool {
    name.contains(['\\', '/', ':'])
}

/// The file names `name` may launch as, in the order a shell tries them.
fn candidate_names(name: &str, pathext: Option<&OsStr>) -> Vec<String> {
    if launchable_extension(name).is_some() {
        return vec![name.to_owned()];
    }
    extensions(pathext)
        .into_iter()
        .map(|extension| format!("{name}{extension}"))
        .collect()
}

/// The launchable extension `name`'s file carries, lowercase, where it carries one.
fn launchable_extension(name: &str) -> Option<String> {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
    let extension = file
        .rfind('.')
        .map(|dot| file[dot..].to_ascii_lowercase())?;
    LAUNCHABLE_EXTENSIONS
        .contains(&extension.as_str())
        .then_some(extension)
}

/// The launchable extensions `PATHEXT` names, lowercase, in its order: Windows matches a file's
/// name whatever its case. A `PATHEXT` naming none of them stands for the default one names.
fn extensions(pathext: Option<&OsStr>) -> Vec<&'static str> {
    let mut named = Vec::new();
    for extension in pathext
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .split(';')
    {
        let extension = extension.trim().to_ascii_lowercase();
        if let Some(known) = LAUNCHABLE_EXTENSIONS
            .iter()
            .find(|known| **known == extension)
            && !named.contains(known)
        {
            named.push(*known);
        }
    }
    if named.is_empty() {
        return LAUNCHABLE_EXTENSIONS.to_vec();
    }
    named
}

/// The directories a Windows `PATH` lists: separated by `;`, with a `"` around any part of an
/// entry keeping a `;` within it, as Windows reads it. Empty entries name nothing.
#[cfg(not(windows))]
fn split_windows_path(path: &str) -> Vec<String> {
    let mut directories = Vec::new();
    let mut directory = String::new();
    let mut quoted = false;
    for character in path.chars() {
        match character {
            '"' => quoted = !quoted,
            ';' if !quoted => directories.push(std::mem::take(&mut directory)),
            character => directory.push(character),
        }
    }
    directories.push(directory);
    directories.retain(|directory| !directory.is_empty());
    directories
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::{OsStr, OsString},
        fs,
        path::{Path, PathBuf},
    };

    use super::{
        Lookup, child_variable, find_launchable, path_directories, refuse_line_breaks_for_batch,
        resolve,
    };

    const PATHEXT: &str = ".COM;.EXE;.BAT;.CMD;.VBS;.JS";

    fn touch(directory: &Path, name: &str) -> PathBuf {
        let file = directory.join(name);
        fs::write(&file, "").expect("write a stand-in executable");
        file
    }

    /// A `PATH` listing `directories`, as Windows separates them.
    fn windows_path(directories: &[&Path]) -> OsString {
        let listed = directories
            .iter()
            .map(|directory| directory.to_str().expect("a UTF-8 temporary directory"))
            .collect::<Vec<_>>();
        OsString::from(listed.join(";"))
    }

    /// A lookup over `path` and `pathext`, with no app execution alias directory.
    fn lookup(path: Option<&OsStr>, pathext: Option<&str>) -> Lookup {
        Lookup {
            path: path.map(OsStr::to_owned),
            pathext: pathext.map(OsString::from),
            windows_apps: None,
        }
    }

    fn resolved(program: &str, path: &OsStr) -> OsString {
        resolve(OsStr::new(program), &[], &lookup(Some(path), Some(PATHEXT)))
    }

    /// A Node.js CLI installs a `.cmd` shim, which a bare name finds through `PATHEXT` in the
    /// first `PATH` directory holding one, as a shell would.
    #[test]
    fn a_bare_name_finds_a_cmd_shim_on_path_through_pathext() {
        let empty = tempfile::tempdir().expect("create a directory");
        let tools = tempfile::tempdir().expect("create a directory");
        let later = tempfile::tempdir().expect("create a directory");
        let shim = touch(tools.path(), "npx.cmd");
        touch(later.path(), "npx.exe");

        let path = windows_path(&[empty.path(), tools.path(), later.path()]);

        assert_eq!(resolved("npx", &path), shim.into_os_string());
    }

    /// A Native Provider's bare name is resolved as any other: a `claude.cmd` an npm install left
    /// in an earlier `PATH` directory is launched ahead of a `claude.exe` in a later one, as a
    /// shell would launch it.
    #[test]
    fn a_native_providers_cmd_shim_earlier_on_path_beats_a_later_exe() {
        let npm = tempfile::tempdir().expect("create a directory");
        let native = tempfile::tempdir().expect("create a directory");
        let shim = touch(npm.path(), "claude.cmd");
        let exe = touch(native.path(), "claude.exe");

        assert_eq!(
            resolved("claude", &windows_path(&[npm.path(), native.path()])),
            shim.into_os_string()
        );
        assert_eq!(
            resolved("claude", &windows_path(&[native.path(), npm.path()])),
            exe.into_os_string()
        );
    }

    /// A shim that cannot be handed a line break is passed over for an `.exe` later on `PATH`, so
    /// a Claude launched with a multi-line system prompt still runs; found alone it is chosen, for
    /// its launch to be refused.
    #[test]
    fn a_shim_is_passed_over_for_a_later_exe_when_an_argument_breaks_a_line() {
        let npm = tempfile::tempdir().expect("create a directory");
        let native = tempfile::tempdir().expect("create a directory");
        let shim = touch(npm.path(), "claude.cmd");
        let exe = touch(native.path(), "claude.exe");
        let breaking = [
            OsString::from("--append-system-prompt"),
            OsString::from("one\ntwo"),
        ];
        let both = lookup(
            Some(&windows_path(&[npm.path(), native.path()])),
            Some(PATHEXT),
        );
        let shim_alone = lookup(Some(&windows_path(&[npm.path()])), Some(PATHEXT));

        assert_eq!(
            resolve(OsStr::new("claude"), &breaking, &both),
            exe.into_os_string()
        );
        assert_eq!(
            resolve(OsStr::new("claude"), &breaking, &shim_alone),
            shim.clone().into_os_string()
        );
        assert!(refuse_line_breaks_for_batch(shim.as_os_str(), &breaking).is_err());
    }

    /// The consumer Copilot app's alias in the app execution alias directory is passed over for
    /// the CLI later on `PATH`, however the directory is spelt there; found alone it launches.
    #[test]
    fn an_app_execution_alias_is_passed_over_for_a_later_executable() {
        let local = tempfile::tempdir().expect("create a directory");
        let windows_apps = local.path().join("Microsoft").join("WindowsApps");
        fs::create_dir_all(&windows_apps).expect("create the alias directory");
        let cli_directory = tempfile::tempdir().expect("create a directory");
        let alias = touch(&windows_apps, "copilot.exe");
        let cli = touch(cli_directory.path(), "copilot.exe");
        let alias_spelt = PathBuf::from(format!(
            "{}{}",
            windows_apps.to_str().expect("a UTF-8 path"),
            std::path::MAIN_SEPARATOR
        ));
        let with_aliases = |path: &[&Path]| Lookup {
            windows_apps: Some(windows_apps.clone()),
            ..lookup(Some(&windows_path(path)), Some(PATHEXT))
        };

        assert_eq!(
            resolve(
                OsStr::new("copilot"),
                &[],
                &with_aliases(&[&alias_spelt, &windows_apps, cli_directory.path()])
            ),
            cli.clone().into_os_string(),
            "an app execution alias never hides an installed command-line program"
        );
        assert_eq!(
            resolve(
                OsStr::new("copilot"),
                &[],
                &with_aliases(&[cli_directory.path(), &windows_apps])
            ),
            cli.into_os_string(),
            "a first match elsewhere stands"
        );
        assert_eq!(
            resolve(OsStr::new("copilot"), &[], &with_aliases(&[&windows_apps])),
            alias.into_os_string(),
            "an alias found alone is what launches"
        );
    }

    /// A child finds its program by its own environment: the last setting `env` makes of a
    /// variable, in whatever case it names it, and otherwise what it inherits.
    #[test]
    fn finding_a_program_passes_over_an_app_execution_alias_as_a_launch_does() {
        let local = tempfile::tempdir().expect("create a directory");
        let windows_apps = local.path().join("Microsoft").join("WindowsApps");
        fs::create_dir_all(&windows_apps).expect("create the alias directory");
        let cli_directory = tempfile::tempdir().expect("create a directory");
        let alias = touch(&windows_apps, "gemini.exe");
        let cli = touch(cli_directory.path(), "gemini.cmd");
        let directories = [windows_apps.clone(), cli_directory.path().to_owned()];

        assert_eq!(
            find_launchable(
                "gemini",
                &directories,
                Some(OsStr::new(PATHEXT)),
                Some(local.path())
            ),
            Some(cli),
        );
        assert_eq!(
            find_launchable(
                "gemini",
                &directories[..1],
                Some(OsStr::new(PATHEXT)),
                Some(local.path())
            ),
            Some(alias),
            "an alias found alone is what is found"
        );
    }

    #[test]
    fn a_child_variable_is_the_last_env_setting_else_the_inherited_one() {
        let env = [
            (OsString::from("PATH"), OsString::from("first")),
            (OsString::from("Other"), OsString::from("other")),
            (OsString::from("Path"), OsString::from("last")),
        ];
        let inherited = |name: &str| (name == "PATHEXT").then(|| OsString::from(".EXE"));

        assert_eq!(
            child_variable(&env, "PATH", inherited),
            Some(OsString::from("last"))
        );
        assert_eq!(
            child_variable(&env, "PATHEXT", inherited),
            Some(OsString::from(".EXE"))
        );
        assert_eq!(child_variable(&env, "LOCALAPPDATA", inherited), None);

        let found = Lookup::for_child(&env, |name| {
            (name == "LOCALAPPDATA").then(|| OsString::from("local"))
        });
        assert_eq!(found.path, Some(OsString::from("last")));
        assert_eq!(found.pathext, None);
        assert_eq!(
            found.windows_apps,
            Some(Path::new("local").join("Microsoft").join("WindowsApps"))
        );
    }

    /// Within one directory `PATHEXT`'s own order decides, whatever case it spells them in.
    #[test]
    fn pathext_order_decides_between_files_of_one_directory() {
        let tools = tempfile::tempdir().expect("create a directory");
        touch(tools.path(), "gemini.cmd");
        let exe = touch(tools.path(), "gemini.exe");
        let path = windows_path(&[tools.path()]);

        assert_eq!(resolved("gemini", &path), exe.clone().into_os_string());
        assert_eq!(
            resolve(
                OsStr::new("gemini"),
                &[],
                &lookup(Some(&path), Some(".Cmd;.Exe"))
            ),
            tools.path().join("gemini.cmd").into_os_string()
        );
    }

    /// A name carrying a launchable extension is found as it is; one whose dot begins no such
    /// extension is still tried with each.
    #[test]
    fn a_name_with_a_launchable_extension_is_found_as_it_is() {
        let tools = tempfile::tempdir().expect("create a directory");
        let shim = touch(tools.path(), "uvx.cmd");
        touch(tools.path(), "uvx.cmd.exe");
        let dotted = touch(tools.path(), "agent.v2.exe");
        let path = windows_path(&[tools.path()]);

        assert_eq!(resolved("uvx.cmd", &path), shim.into_os_string());
        assert_eq!(resolved("agent.v2", &path), dotted.into_os_string());
    }

    /// A name with a directory of its own is looked for there alone, never on `PATH`.
    #[test]
    fn a_name_with_a_directory_is_looked_for_there_alone() {
        let own = tempfile::tempdir().expect("create a directory");
        let tools = tempfile::tempdir().expect("create a directory");
        let shim = touch(own.path(), "agent.bat");
        touch(tools.path(), "other.exe");
        let path = windows_path(&[tools.path()]);
        let named = own.path().join("agent");

        assert_eq!(
            resolved(named.to_str().expect("a UTF-8 path"), &path),
            shim.into_os_string()
        );
        let other = own.path().join("other");
        assert_eq!(
            resolved(other.to_str().expect("a UTF-8 path"), &path),
            other.into_os_string(),
            "nothing in its own directory answers, so it launches as named"
        );
    }

    /// A name nothing answers to is launched as it came, to fail as not found; nor is a file
    /// `PATHEXT` names but Windows cannot launch on its own ever chosen.
    #[test]
    fn a_name_nothing_launchable_answers_to_is_handed_back_as_it_came() {
        let tools = tempfile::tempdir().expect("create a directory");
        touch(tools.path(), "agent.vbs");
        touch(tools.path(), "agent");
        let path = windows_path(&[tools.path()]);

        assert_eq!(resolved("agent", &path), OsString::from("agent"));
        assert_eq!(
            resolve(OsStr::new("agent"), &[], &lookup(None, None)),
            OsString::from("agent")
        );
    }

    /// With no `PATHEXT`, or one naming nothing launchable, the default extensions stand.
    #[test]
    fn a_missing_pathext_stands_for_the_default_extensions() {
        let tools = tempfile::tempdir().expect("create a directory");
        let shim = touch(tools.path(), "npx.cmd");
        let path = windows_path(&[tools.path()]);

        assert_eq!(
            resolve(OsStr::new("npx"), &[], &lookup(Some(&path), None)),
            shim.clone().into_os_string()
        );
        assert_eq!(
            resolve(OsStr::new("npx"), &[], &lookup(Some(&path), Some(".PS1"))),
            shim.into_os_string()
        );
    }

    #[test]
    fn a_windows_path_splits_on_semicolons_outside_quotes() {
        assert_eq!(
            path_directories(OsStr::new(r#"C:\bin;;"C:\odd;dir"\tools;D:\last"#)),
            [r"C:\bin", r"C:\odd;dir\tools", r"D:\last"].map(PathBuf::from)
        );
    }

    /// `cmd.exe` ends a batch file's command line at a line break, so a shim is never handed one;
    /// an `.exe` takes its arguments whole, so one is.
    #[test]
    fn a_batch_shim_is_refused_an_argument_holding_a_line_break() {
        let breaking = [OsString::from("--prompt"), OsString::from("one\ntwo")];
        let returning = [OsString::from("one\rtwo")];
        let plain = [OsString::from("--acp"), OsString::from("one two")];

        for shim in [r"C:\tools\npx.cmd", r"C:\tools\AGENT.BAT"] {
            assert!(refuse_line_breaks_for_batch(OsStr::new(shim), &breaking).is_err());
            assert!(refuse_line_breaks_for_batch(OsStr::new(shim), &returning).is_err());
            assert_eq!(
                refuse_line_breaks_for_batch(OsStr::new(shim), &plain),
                Ok(())
            );
        }
        assert_eq!(
            refuse_line_breaks_for_batch(OsStr::new(r"C:\tools\claude.exe"), &breaking),
            Ok(())
        );
    }
}

/// A harness launched on Windows by the bare name of a `.cmd` shim, as an ACP Provider's `npx`
/// is, runs; and one handed a line break is refused before anything is launched.
#[cfg(all(test, windows))]
mod launch_tests {
    use std::ffi::OsString;

    use crate::provider::harness::{HarnessSpec, run_harness_to_completion};

    fn shim_spec(directory: &std::path::Path, args: Vec<OsString>) -> HarnessSpec {
        // Ahead of what the test inherits, which still finds what runs the shim.
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(directory.to_owned()).chain(std::env::split_paths(&inherited)),
        )
        .expect("join the PATH");
        HarnessSpec {
            executable: OsString::from("shaman-fixture-shim"),
            args,
            name: "Fixture shim".to_owned(),
            cwd: None,
            env: vec![
                (OsString::from("PATH"), path),
                (
                    OsString::from("PATHEXT"),
                    OsString::from(".COM;.EXE;.BAT;.CMD"),
                ),
            ],
            install_fix: "install the fixture shim".into(),
        }
    }

    fn shim_directory() -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("create a directory");
        std::fs::write(
            directory.path().join("shaman-fixture-shim.cmd"),
            "@echo off\r\necho shim ran %1\r\n",
        )
        .expect("write the shim");
        directory
    }

    #[tokio::test]
    async fn a_bare_name_launches_the_cmd_shim_pathext_finds() {
        let directory = shim_directory();

        let run = run_harness_to_completion(
            &shim_spec(directory.path(), vec![OsString::from("hello")]),
            String::new(),
        )
        .await
        .expect("the shim runs");

        assert!(
            run.status.success(),
            "the shim exits cleanly: {}",
            run.stderr
        );
        assert!(
            run.stdout.contains("shim ran hello"),
            "the shim ran with its argument: {:?}",
            run.stdout
        );
    }

    #[tokio::test]
    async fn a_cmd_shim_handed_a_line_break_is_refused_before_it_launches() {
        let directory = shim_directory();

        let Err(refused) = run_harness_to_completion(
            &shim_spec(directory.path(), vec![OsString::from("one\r\necho two")]),
            String::new(),
        )
        .await
        else {
            panic!("a line break reaches no batch file");
        };

        assert!(
            refused.to_string().contains("line break"),
            "the refusal says why: {refused}"
        );
        assert_eq!(refused.unavailability(), None, "nothing is missing");
    }
}
