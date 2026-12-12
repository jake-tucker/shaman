//! Optional Cargo rustc wrapper. Build with rustc alone, before the workspace
//! has been built. See docs/performance/worktree-cache.md for setup.

use std::env;
use std::ffi::{OsStr, OsString};

fn remap(args: &[OsString], basedirs: &OsStr) -> Option<OsString> {
    // Cargo supplies one checkout root, usually ending in "/.". Other projects
    // may use sccache with several unrelated roots. Don't conflate those.
    let mut roots = env::split_paths(basedirs);
    let root = roots.next()?;
    if !root.is_absolute() || roots.next().is_some() {
        return None;
    }

    // sccache hashes the metadata of a library's dependencies. Proc macros
    // and crates bundling native archives can be rebuilt in every checkout,
    // leaving the checkout path in that metadata even with SCCACHE_BASEDIRS.
    let needs_remap = args.windows(2).any(|pair| {
        (pair[0] == "--crate-type" && pair[1] == "proc-macro")
            || (pair[0] == "-l" && pair[1].as_encoded_bytes().starts_with(b"static="))
    });
    if !needs_remap
        || args
            .iter()
            .any(|arg| arg.as_encoded_bytes().starts_with(b"--remap-path-"))
    {
        return None;
    }
    let mut flag = OsString::from("--remap-path-prefix=");
    flag.push(root.components().as_path());
    flag.push("=.");
    Some(flag)
}

#[cfg(not(test))]
fn main() -> std::io::Result<()> {
    // The wrapper is itself named sccache so cc-rs can use it too. Windows
    // searches the executable's own directory before the parent's PATH.
    let real = env!(
        "SHAMAN_SCCACHE",
        "set SHAMAN_SCCACHE to the full path of sccache when compiling this wrapper"
    );
    if !std::path::Path::new(real).is_absolute() {
        return Err(std::io::Error::other("expected an absolute sccache path"));
    }
    let args: Vec<_> = env::args_os().skip(1).collect();
    let mut cache = std::process::Command::new(real);
    cache.args(&args);
    if let Some(flag) = env::var_os("SCCACHE_BASEDIRS").and_then(|dirs| remap(&args, &dirs)) {
        cache.arg(flag);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(cache.exec())
    }
    #[cfg(not(unix))]
    {
        std::process::exit(cache.status()?.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_can_supply_a_root_with_spaces_and_a_trailing_dot() {
        let root = env::current_dir().unwrap().join("a checkout");
        let dirs = root.join(".");
        let mut expected = OsString::from("--remap-path-prefix=");
        expected.push(root);
        expected.push("=.");
        for flags in [
            ["rustc", "--crate-type", "proc-macro"],
            ["rustc", "-l", "static=bridge"],
        ] {
            let args = flags.map(OsString::from);
            assert_eq!(remap(&args, dirs.as_os_str()).as_ref(), Some(&expected));
        }
    }

    #[test]
    fn leave_other_compilations_and_explicit_remappings_alone() {
        let root = env::current_dir().unwrap();
        let dirs = root.as_os_str();
        for flags in [
            &["rustc", "--crate-type", "lib"][..],
            &["rustc", "-l", "framework=Foundation"],
            &[
                "rustc",
                "--crate-type",
                "proc-macro",
                "--remap-path-prefix=a=b",
            ],
            &["cc", "-c", "bridge.c"],
        ] {
            let args: Vec<_> = flags.iter().map(OsString::from).collect();
            assert_eq!(remap(&args, dirs), None);
        }
    }

    #[test]
    fn require_one_absolute_root() {
        let root = env::current_dir().unwrap();
        let multiple = env::join_paths([root.join("one"), root.join("two")]).unwrap();
        let args = ["rustc", "--crate-type", "proc-macro"].map(OsString::from);
        for dirs in [OsStr::new(""), OsStr::new("relative"), &multiple] {
            assert_eq!(remap(&args, dirs), None);
        }
    }
}
