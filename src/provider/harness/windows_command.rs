//! Finding a harness executable named as a Windows shell would take it.
//!
//! Windows launches a process by the file it names, and finds a bare name on `PATH` only as an
//! `.exe`. A CLI installed by a Node.js or Python package manager is often no `.exe` at all but a
//! `.cmd` shim beside one — `npx.cmd`, `gemini.cmd` — which a shell finds through `PATHEXT` and a
//! launch by bare name never does. So a bare or extensionless name is resolved here, against `PATH`
//! and `PATHEXT` as a shell would, before it is launched.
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
    path::Path,
};

/// The extensions of files Windows launches directly or through `cmd.exe`, lowercase. Whatever
/// else `PATHEXT` names — `.vbs`, `.ps1` — needs a host of its own and is never launched here.
const LAUNCHABLE_EXTENSIONS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

/// The extensions of the files `cmd.exe` runs, which cannot be handed a line break.
const BATCH_EXTENSIONS: [&str; 2] = [".bat", ".cmd"];

/// What `program` launches as, given the `PATH` and `PATHEXT` the child would see: a name
/// already carrying a launchable extension is found on `PATH` as it is, any other is tried with
/// each extension `PATHEXT` names in its order, and a name with a directory of its own is looked
/// for there alone. A name nothing answers to is handed back as it came, so the launch fails as
/// not found, as it would have.
pub(super) fn resolve(program: &OsStr, path: Option<&OsStr>, pathext: Option<&OsStr>) -> OsString {
    let Some(name) = program.to_str() else {
        return program.to_owned();
    };
    let names = candidate_names(name, pathext);
    let found = if has_directory(name) {
        names
            .into_iter()
            .find(|candidate| Path::new(candidate).is_file())
    } else {
        path.and_then(OsStr::to_str)
            .map(split_windows_path)
            .unwrap_or_default()
            .into_iter()
            .flat_map(|directory| {
                names
                    .iter()
                    .map(move |candidate| Path::new(&directory).join(candidate))
            })
            .find(|candidate| candidate.is_file())
            .map(|candidate| candidate.to_string_lossy().into_owned())
    };
    found.map_or_else(|| program.to_owned(), OsString::from)
}

/// Refuses `args` for `program` where `program` is a batch shim and an argument holds a line
/// break, answering what is refused.
pub(super) fn refuse_line_breaks_for_batch(
    program: &OsStr,
    args: &[OsString],
) -> Result<(), &'static str> {
    let is_batch = program
        .to_str()
        .and_then(launchable_extension)
        .is_some_and(|extension| BATCH_EXTENSIONS.contains(&extension.as_str()));
    let breaks_a_line = args.iter().any(|arg| {
        arg.as_encoded_bytes()
            .iter()
            .any(|byte| matches!(byte, b'\r' | b'\n'))
    });
    if is_batch && breaks_a_line {
        return Err("an argument holds a line break, which a Windows batch file cannot be handed");
    }
    Ok(())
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

    use super::{refuse_line_breaks_for_batch, resolve, split_windows_path};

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

    fn resolved(program: &str, path: &OsStr) -> OsString {
        resolve(OsStr::new(program), Some(path), Some(OsStr::new(PATHEXT)))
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
                Some(&path),
                Some(OsStr::new(".Cmd;.Exe"))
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
            resolve(OsStr::new("agent"), None, None),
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
            resolve(OsStr::new("npx"), Some(&path), None),
            shim.clone().into_os_string()
        );
        assert_eq!(
            resolve(OsStr::new("npx"), Some(&path), Some(OsStr::new(".PS1"))),
            shim.into_os_string()
        );
    }

    #[test]
    fn a_windows_path_splits_on_semicolons_outside_quotes() {
        assert_eq!(
            split_windows_path(r#"C:\bin;;"C:\odd;dir"\tools;D:\last"#),
            [r"C:\bin", r"C:\odd;dir\tools", r"D:\last"]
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
