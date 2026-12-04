//! Assembles, signs and checks a release's manifest (ADR-0098), with the same parser, verifier and key table an
//! installed Shaman verifies an update by.
//!
//! ```text
//! cargo run -p shaman-release-manifest -- assemble --tag <tag> --assets-dir <dir> --out-dir <dir> [--allow-partial-desktop]
//! cargo run -p shaman-release-manifest -- sign --manifest <path> --out <sig-path>
//! cargo run -p shaman-release-manifest -- verify --manifest <path> --sig <path> [--assets-dir <dir>]
//! cargo run -p shaman-release-manifest -- keygen [--role <role>]
//! cargo run -p shaman-release-manifest -- inspect-key [--role <role>] < key.b64
//! cargo run -p shaman-release-manifest -- verify-draft <tag>
//! ```
//!
//! `docs/release-signing.md` says when each is run.

mod assemble;
mod notes;
#[cfg(test)]
#[path = "../../tests/support/mod.rs"]
mod support;
mod verify;

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use shaman_release_manifest::{
    EMBEDDED_PUBLIC_KEYS, MANIFEST_FILE, RELEASE_NOTES_FILE, REPOSITORY, ReleaseNotes, SigningKey,
    TrustedKey, Version, sign_manifest, verify_signatures,
};

use crate::{
    assemble::{MissingArchives, assemble},
    verify::{GhCli, check_release_files, key_ids, read, verify_documents, verify_draft},
};

/// The release environment's secret holding the primary signing key, base64 PKCS#8 v2.
const PRIMARY_KEY_VAR: &str = "SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64";
/// The secret holding the next key while a rotation dual-signs, if any.
const NEXT_KEY_VAR: &str = "SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64";
/// Where the embedded key table is, for what this prints.
const KEYS_SOURCE: &str = "crates/shaman-release-manifest/src/keys.rs";

#[derive(Parser)]
#[command(
    name = "shaman-release-manifest",
    about = "Assembles, signs and checks a Shaman release's signed manifest (ADR-0098)."
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Writes manifest.json and release-notes.json for a release from its downloaded archives.
    Assemble {
        /// The release's tag, like v1.2.3.
        #[arg(long)]
        tag: String,
        /// Where the release's archives (and their .sha256 files) were downloaded.
        #[arg(long)]
        assets_dir: PathBuf,
        /// Where to write manifest.json and release-notes.json.
        #[arg(long)]
        out_dir: PathBuf,
        /// Leave out a target whose desktop archive is missing; every bare archive is still required.
        #[arg(long)]
        allow_partial_desktop: bool,
        /// Take release-notes.json as already written instead of rendering the last 20 stable releases' notes
        /// with git-cliff.
        #[arg(long)]
        release_notes: Option<PathBuf>,
        /// The checkout whose tags and cliff.toml the notes are rendered from.
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },
    /// Signs manifest.json with the keys in SHAMAN_RELEASE_SIGNING_KEY_PKCS8_B64 and, while a rotation dual-signs,
    /// SHAMAN_RELEASE_SIGNING_KEY_NEXT_PKCS8_B64, then verifies what it wrote as a client would.
    Sign {
        #[arg(long)]
        manifest: PathBuf,
        /// Where to write manifest.json.sig.
        #[arg(long)]
        out: PathBuf,
        /// Sign with keys the embedded key table does not hold, verifying against them instead. For tests and dry
        /// runs only: no build trusts what this signs.
        #[arg(long)]
        allow_test_keys: bool,
    },
    /// Verifies manifest.json and manifest.json.sig as a client would, and the release's files against them.
    Verify {
        #[arg(long)]
        manifest: PathBuf,
        #[arg(long)]
        sig: PathBuf,
        /// Also hold release-notes.json and every archive in this directory to the digests and sizes pinned.
        #[arg(long)]
        assets_dir: Option<PathBuf>,
        /// The tag the release must be for; by default, the one the signed manifest names.
        #[arg(long)]
        tag: Option<String>,
        /// Also hold the release to being installable over a running build of this version: newer than it, and
        /// needing no newer updater.
        #[arg(long)]
        running_version: Option<Version>,
        /// Trust this raw Ed25519 public key, in lowercase hex, instead of the embedded key table. Repeatable.
        #[arg(long = "trusted-key", value_name = "HEX")]
        trusted_keys: Vec<String>,
    },
    /// Generates a signing key and prints it as base64 PKCS#8 v2 with its key_id and embedded key table entry.
    Keygen {
        /// What the key is for, named in the printed table entry's comment.
        #[arg(long, default_value = "primary")]
        role: String,
    },
    /// Reads a base64 PKCS#8 v2 signing key from standard input and prints its key_id and embedded key table entry.
    InspectKey {
        #[arg(long, default_value = "primary")]
        role: String,
    },
    /// Downloads a draft release and checks it is ready to publish: every archive, the manifest, its signatures and
    /// the release notes, verified against the embedded key table, and their build provenance attested.
    VerifyDraft {
        /// The draft release's tag.
        tag: String,
        /// The repository the draft is on.
        #[arg(long, default_value = REPOSITORY)]
        repo: String,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Commands::Assemble {
            tag,
            assets_dir,
            out_dir,
            allow_partial_desktop,
            release_notes,
            repo,
        } => run_assemble(
            &tag,
            &assets_dir,
            &out_dir,
            allow_partial_desktop,
            release_notes.as_deref(),
            &repo,
        ),
        Commands::Sign {
            manifest,
            out,
            allow_test_keys,
        } => run_sign(&manifest, &out, allow_test_keys),
        Commands::Verify {
            manifest,
            sig,
            assets_dir,
            tag,
            running_version,
            trusted_keys,
        } => run_verify(
            &manifest,
            &sig,
            assets_dir.as_deref(),
            tag.as_deref(),
            running_version,
            &trusted_keys,
        ),
        Commands::Keygen { role } => run_keygen(&role),
        Commands::InspectKey { role } => run_inspect_key(&role),
        Commands::VerifyDraft { tag, repo } => {
            verify_draft(&tag, &repo, &GhCli, EMBEDDED_PUBLIC_KEYS)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_assemble(
    tag: &str,
    assets_dir: &Path,
    out_dir: &Path,
    allow_partial_desktop: bool,
    release_notes: Option<&Path>,
    repo: &Path,
) -> Result<()> {
    let notes: ReleaseNotes = match release_notes {
        Some(path) => serde_json::from_slice(&read(path)?)
            .with_context(|| format!("{} is not release notes", path.display()))?,
        None => {
            let tags = notes::stable_tags(repo)?;
            notes::collect_release_notes(&tags, tag, |previous, tag| {
                notes::render_with_git_cliff(repo, previous, tag)
            })?
        }
    };
    let assembled = assemble(tag, assets_dir, &notes, allow_partial_desktop).map_err(|error| {
        match error.downcast_ref::<MissingArchives>() {
            Some(missing) if missing.any_desktop => error.context(
                "--allow-partial-desktop leaves out a missing desktop archive, never a bare one",
            ),
            _ => error,
        }
    })?;
    fs::create_dir_all(out_dir)
        .with_context(|| format!("could not create {}", out_dir.display()))?;
    write(&out_dir.join(MANIFEST_FILE), &assembled.manifest)?;
    write(&out_dir.join(RELEASE_NOTES_FILE), &assembled.release_notes)?;
    for triple in &assembled.missing_desktop {
        eprintln!(
            "warning: left out the desktop archive for {triple}, which {} lacks",
            assets_dir.display()
        );
    }
    println!(
        "wrote {} and {} for {tag} ({} releases' notes)",
        out_dir.join(MANIFEST_FILE).display(),
        out_dir.join(RELEASE_NOTES_FILE).display(),
        notes.releases.len()
    );
    Ok(())
}

/// The signing keys the environment configures: the primary, required, and the next, while a rotation dual-signs.
/// A variable set but empty counts as unset, as an Actions secret that does not exist reads.
fn configured_keys() -> Result<Vec<SigningKey>> {
    let read = |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|value| !value.trim().is_empty())
    };
    let Some(primary) = read(PRIMARY_KEY_VAR) else {
        bail!("{PRIMARY_KEY_VAR} is not set; it holds the primary signing key as base64 PKCS#8 v2");
    };
    let mut keys = vec![SigningKey::from_pkcs8_base64(&primary).context(PRIMARY_KEY_VAR)?];
    if let Some(next) = read(NEXT_KEY_VAR) {
        keys.push(SigningKey::from_pkcs8_base64(&next).context(NEXT_KEY_VAR)?);
    }
    Ok(keys)
}

fn run_sign(manifest_path: &Path, out: &Path, allow_test_keys: bool) -> Result<()> {
    let keys = configured_keys()?;
    let trusted: Vec<TrustedKey> = if allow_test_keys {
        eprintln!("warning: signing with test keys; no build trusts what this signs");
        keys.iter().map(SigningKey::trusted_key).collect()
    } else {
        for key in &keys {
            if !EMBEDDED_PUBLIC_KEYS.contains(&key.trusted_key()) {
                bail!(
                    "signing key {} is not in EMBEDDED_PUBLIC_KEYS ({KEYS_SOURCE}) at this commit, so no build would \
                     trust what it signs; commit its public key there first (docs/release-signing.md)",
                    key.key_id()
                );
            }
        }
        EMBEDDED_PUBLIC_KEYS.to_vec()
    };
    let manifest = read(manifest_path)?;
    let signatures = sign_manifest(&manifest, &keys)?;

    // What was signed is verified as a client verifies it, and every configured key's signature must verify.
    let verified = verify_signatures(&manifest, &signatures, &trusted)
        .context("the signatures just made do not verify")?;
    for key in &keys {
        if !verified.signed_by().contains(&key.key_id()) {
            bail!(
                "the signature just made by key {} does not verify",
                key.key_id()
            );
        }
    }
    let parsed = verified
        .parse()
        .context("the signed manifest does not read back")?;
    write(out, &signatures)?;
    println!(
        "signed {} for {} with {} and verified it: {}",
        manifest_path.display(),
        parsed.tag,
        key_ids(verified.signed_by()),
        out.display()
    );
    Ok(())
}

fn run_verify(
    manifest_path: &Path,
    sig_path: &Path,
    assets_dir: Option<&Path>,
    tag: Option<&str>,
    running_version: Option<Version>,
    trusted_keys: &[String],
) -> Result<()> {
    let trusted: Vec<TrustedKey> = if trusted_keys.is_empty() {
        EMBEDDED_PUBLIC_KEYS.to_vec()
    } else {
        trusted_keys
            .iter()
            .map(|text| {
                TrustedKey::parse_public_key_hex(text).with_context(|| {
                    format!(
                        "{text:?} is not a raw Ed25519 public key in 64 lowercase hex characters"
                    )
                })
            })
            .collect::<Result<_>>()?
    };
    let release = verify_documents(manifest_path, sig_path, &trusted, tag, running_version)?;
    if let Some(dir) = assets_dir {
        check_release_files(&release.manifest, dir)?;
    }
    println!(
        "{} verified for {}, signed by {}{}",
        manifest_path.display(),
        release.manifest.tag,
        key_ids(&release.signed_by),
        if assets_dir.is_some() {
            format!(
                "; release-notes.json and all {} archives match",
                release.manifest.artifacts.iter().count()
            )
        } else {
            String::new()
        }
    );
    Ok(())
}

fn print_key(key: &SigningKey, role: &str) {
    let trusted = key.trusted_key();
    println!("key_id: {}", key.key_id());
    println!("public_key: {}", trusted.public_key_hex());
    println!();
    println!("Entry for EMBEDDED_PUBLIC_KEYS in {KEYS_SOURCE}:");
    print!("{}", trusted.rust_entry(role));
}

fn run_keygen(role: &str) -> Result<()> {
    let (key, document) = SigningKey::generate()?;
    println!("pkcs8_base64: {document}");
    print_key(&key, role);
    Ok(())
}

fn run_inspect_key(role: &str) -> Result<()> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("could not read the key from standard input")?;
    let key = SigningKey::from_pkcs8_base64(&text)?;
    print_key(&key, role);
    Ok(())
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes).with_context(|| format!("could not write {}", path.display()))
}
