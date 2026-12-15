//! Writes the Pairing wire's schema, checks it, and maintains the pinned
//! floor-release manifest (`pairing-floor.json`).
//!
//! ```text
//! cargo run -p shaman-pairing-wire -- write
//! cargo run -p shaman-pairing-wire -- check [--base <schema>]
//! cargo run -p shaman-pairing-wire -- check-floor [--manifest <path>]
//! cargo run -p shaman-pairing-wire -- rebind-floor \
//!     --protocol-floor <N> --protocol-version <N> --package-version <V> \
//!     (--revision <SHA> | --pending-cutover) --toolchain <T> --cargo-lock-sha256 <SHA256> \
//!     [--notes <TEXT>] [--manifest <path>]
//! cargo run -p shaman-pairing-wire -- pin-floor \
//!     --revision <SHA> [--cargo-lock-sha256 <SHA256>] [--manifest <path>]
//! ```
//!
//! `write` writes `pairing-wire.json` from the types. `check` fails where
//! that file is not what `write` would write, or where an answer carries an
//! enum an older reader could not read a new kind of; and, given the schema a
//! change started from as `--base`, where the change is one an older side
//! could not survive and the floor did not rise with it.
//!
//! `check-floor` verifies that `pairing-floor.json` matches the current
//! `PROTOCOL_FLOOR` and `PROTOCOL_VERSION` and pins a reproducible revision,
//! toolchain, lockfile digest, and `--locked` build command. `rebind-floor`
//! moves the outgoing floor into `preceding_floor` and binds the new floor at
//! a deliberate cutover (using `--pending-cutover` while a cutover PR's merge
//! SHA is not yet known). `pin-floor` replaces a pending `"HEAD"` cutover
//! revision with the exact merged commit SHA once the cutover lands on `main`.

use std::{fs, path::PathBuf, process::ExitCode};

use serde_json::Value;
use shaman_pairing_wire::{
    FLOOR_MANIFEST_FILE, PENDING_CUTOVER_REVISION, PinnedFloorBuild, SCHEMA_FILE, judge,
    load_floor_manifest, pairing_wire, pin_cutover_revision, rebind_floor, validate_floor_manifest,
    written, written_floor_manifest,
};
use shaman_protocol::{PROTOCOL_FLOOR, PROTOCOL_VERSION};

const USAGE: &str = "usage: shaman-pairing-wire write | check [--base <schema>] | check-floor [--manifest <path>] | rebind-floor --protocol-floor <N> --protocol-version <N> --package-version <V> (--revision <SHA> | --pending-cutover) --toolchain <T> --cargo-lock-sha256 <SHA256> [--notes <TEXT>] [--manifest <path>] | pin-floor --revision <SHA> [--cargo-lock-sha256 <SHA256>] [--manifest <path>]";

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let result = match arguments[..] {
        ["write"] => write(),
        ["check"] => check(None),
        ["check", "--base", base] => check(Some(PathBuf::from(base))),
        ["check-floor"] => check_floor(PathBuf::from(FLOOR_MANIFEST_FILE)),
        ["check-floor", "--manifest", path] => check_floor(PathBuf::from(path)),
        ["rebind-floor", ref rest @ ..] => rebind_floor_cmd(rest),
        ["pin-floor", ref rest @ ..] => pin_floor_cmd(rest),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn check_floor(path: PathBuf) -> Result<(), String> {
    let manifest = load_floor_manifest(&path).map_err(|error| error.to_string())?;
    validate_floor_manifest(&manifest, PROTOCOL_FLOOR, PROTOCOL_VERSION)
        .map_err(|error| error.to_string())?;
    let rev_short = manifest
        .current_floor
        .revision
        .get(..12)
        .unwrap_or(&manifest.current_floor.revision);
    println!(
        "pairing floor manifest OK: current floor {} (v{}, rev {}, toolchain {}), preceding {}",
        manifest.current_floor.protocol_floor,
        manifest.current_floor.package_version,
        rev_short,
        manifest.current_floor.toolchain,
        manifest
            .preceding_floor
            .as_ref()
            .map_or_else(|| "none".to_owned(), |p| p.protocol_floor.to_string()),
    );
    Ok(())
}

fn rebind_floor_cmd(args: &[&str]) -> Result<(), String> {
    let mut protocol_floor: Option<u32> = None;
    let mut protocol_version: Option<u32> = None;
    let mut package_version: Option<String> = None;
    let mut revision: Option<String> = None;
    let mut toolchain: Option<String> = None;
    let mut cargo_lock_sha256: Option<String> = None;
    let mut notes = String::new();
    let mut manifest_path = PathBuf::from(FLOOR_MANIFEST_FILE);

    let mut i = 0;
    while i < args.len() {
        let flag = args[i];
        if flag == "--pending-cutover" {
            revision = Some(PENDING_CUTOVER_REVISION.to_owned());
            i += 1;
            continue;
        }
        let value = args
            .get(i + 1)
            .copied()
            .ok_or_else(|| format!("missing value for {flag}\n{USAGE}"))?;
        match flag {
            "--protocol-floor" => {
                protocol_floor = Some(
                    value
                        .parse()
                        .map_err(|e| format!("invalid --protocol-floor {value:?}: {e}"))?,
                );
            }
            "--protocol-version" => {
                protocol_version = Some(
                    value
                        .parse()
                        .map_err(|e| format!("invalid --protocol-version {value:?}: {e}"))?,
                );
            }
            "--package-version" => package_version = Some(value.to_owned()),
            "--revision" => revision = Some(value.to_owned()),
            "--toolchain" => toolchain = Some(value.to_owned()),
            "--cargo-lock-sha256" => cargo_lock_sha256 = Some(value.to_owned()),
            "--notes" => notes = value.to_owned(),
            "--manifest" => manifest_path = PathBuf::from(value),
            other => return Err(format!("unknown flag {other:?}\n{USAGE}")),
        }
        i += 2;
    }

    let current = load_floor_manifest(&manifest_path).map_err(|error| error.to_string())?;
    let new_floor = PinnedFloorBuild {
        protocol_floor: protocol_floor.ok_or("--protocol-floor is required")?,
        protocol_version: protocol_version.ok_or("--protocol-version is required")?,
        package_version: package_version.ok_or("--package-version is required")?,
        revision: revision.ok_or("--revision or --pending-cutover is required")?,
        toolchain: toolchain.ok_or("--toolchain is required")?,
        cargo_lock_sha256: cargo_lock_sha256.ok_or("--cargo-lock-sha256 is required")?,
        build_command: current.current_floor.build_command.clone(),
        notes,
    };
    let rebound = rebind_floor(&current, new_floor).map_err(|error| error.to_string())?;
    fs::write(&manifest_path, written_floor_manifest(&rebound))
        .map_err(|error| format!("could not write {}: {error}", manifest_path.display()))?;
    println!(
        "rebound {} to floor {} (rev {}, retained preceding floor {})",
        manifest_path.display(),
        rebound.current_floor.protocol_floor,
        rebound.current_floor.revision,
        rebound
            .preceding_floor
            .as_ref()
            .expect("rebind retains preceding floor")
            .protocol_floor,
    );
    Ok(())
}

fn pin_floor_cmd(args: &[&str]) -> Result<(), String> {
    let mut revision: Option<String> = None;
    let mut cargo_lock_sha256: Option<String> = None;
    let mut manifest_path = PathBuf::from(FLOOR_MANIFEST_FILE);

    let mut i = 0;
    while i < args.len() {
        let flag = args[i];
        let value = args
            .get(i + 1)
            .copied()
            .ok_or_else(|| format!("missing value for {flag}\n{USAGE}"))?;
        match flag {
            "--revision" => revision = Some(value.to_owned()),
            "--cargo-lock-sha256" => cargo_lock_sha256 = Some(value.to_owned()),
            "--manifest" => manifest_path = PathBuf::from(value),
            other => return Err(format!("unknown flag {other:?}\n{USAGE}")),
        }
        i += 2;
    }

    let current = load_floor_manifest(&manifest_path).map_err(|error| error.to_string())?;
    let pinned = pin_cutover_revision(
        &current,
        revision.ok_or("--revision is required")?,
        cargo_lock_sha256,
    )
    .map_err(|error| error.to_string())?;
    fs::write(&manifest_path, written_floor_manifest(&pinned))
        .map_err(|error| format!("could not write {}: {error}", manifest_path.display()))?;
    println!(
        "pinned {} floor {} to revision {}",
        manifest_path.display(),
        pinned.current_floor.protocol_floor,
        pinned.current_floor.revision,
    );
    Ok(())
}

fn write() -> Result<(), String> {
    fs::write(SCHEMA_FILE, written(&pairing_wire()))
        .map_err(|error| format!("could not write {SCHEMA_FILE}: {error}"))?;
    println!("wrote {SCHEMA_FILE}");
    Ok(())
}

fn check(base: Option<PathBuf>) -> Result<(), String> {
    let current = pairing_wire();
    let committed = fs::read_to_string(SCHEMA_FILE)
        .map_err(|error| format!("could not read {SCHEMA_FILE}: {error}"))?;
    // A checkout on Windows may have turned the file's line endings.
    if committed.replace("\r\n", "\n") != written(&current) {
        return Err(format!(
            "{SCHEMA_FILE} is not the schema the Pairing wire's types describe; write it again \
             with `cargo run -p shaman-pairing-wire -- write` and commit it"
        ));
    }
    // Without the schema a change started from, the schema is judged against
    // itself, which says what it holds that no older reader could read.
    let base: Value = match base {
        None => current.clone(),
        Some(base) => serde_json::from_str(
            &fs::read_to_string(&base)
                .map_err(|error| format!("could not read {}: {error}", base.display()))?,
        )
        .map_err(|error| format!("{} is not a schema: {error}", base.display()))?,
    };
    let verdict = judge(&base, &current)?;
    print!("{}", verdict.report());
    if verdict.passes() {
        Ok(())
    } else {
        Err("the Pairing wire's schema does not pass its check: see each error above".to_owned())
    }
}
