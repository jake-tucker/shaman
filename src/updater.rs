//! The updater both a Server and a standalone `shaman update` run (ADR-0098, ADR-0099): it finds whether a newer
//! stable release is published, verifies its signed manifest before reading it, downloads, verifies, unpacks and
//! smoke-checks the archive this install takes, and keeps what it staged under `<data_dir>/updates/`. It asks for no
//! elevation, and asks nothing of the network at all for a build that is no official release or runs from somewhere
//! that does not last. Applying a staged update is the apply helper's, which it hands over to.

mod access;
mod apply;
#[cfg(target_os = "macos")]
mod codesign;
mod fetch;
mod install;
mod store;
#[cfg(shaman_updater_test_override)]
pub mod test_seam;
mod unpack;

use std::path::{Path, PathBuf};

use shaman_release_manifest::{
    Artifact, MANIFEST_FILE, MAX_MANIFEST_BYTES, MAX_SIGNATURES_BYTES, Manifest,
    RELEASE_NOTES_FILE, ReleaseNotes, ReleaseTrack, RequestedRelease, SIGNATURES_FILE, VerifyError,
    Version,
};

pub use access::{
    ApplyLauncher, CodeRequirements, HelperExit, InstallSource, InstallTarget, LaunchHelper,
    PayloadChecks, ReleaseSource, SmokeCheck, TARGET_TRIPLE, UpdaterAccess, UpdaterTimings,
    reported_version, this_version,
};
#[cfg(shaman_updater_test_override)]
pub use access::{FaultMode, TEST_CONFIG_VARIABLE, TestRole, this_test_binary};
pub use apply::{ApplyOutcome, UPDATE_LOG_FILE, apply, run_from_handoff};
pub(crate) use apply::{
    apply_logged, apply_under_way, desktop_running, sweep_unfinished_apply, take_apply_failure,
};
pub(crate) use fetch::FetchError;
use fetch::{Latest, ReleaseHttp};
pub(crate) use install::{Platform, apply_guidance, guidance_for, installed_shaman};
pub use store::ApplyHandoff;

/// Verified, unpacked bare Linux `shaman` binary acquired on Windows via
/// ADR-0098 release manifests for atomic stdin delivery into WSL2.
pub(crate) struct VerifiedBareLinuxRelease {
    pub(crate) version: Version,
    pub(crate) binary_bytes: Vec<u8>,
}

/// Fetches, Ed25519-verifies, SHA-256/size-verifies, and unpacks the bare
/// Linux `shaman` binary for `target_triple` at `requested_tag` (`v<version>`
/// or `"latest"`), streaming `(bytes_downloaded, total_bytes)` progress.
pub(crate) async fn fetch_bare_linux_release(
    source: &ReleaseSource,
    requested_tag: &str,
    target_triple: &str,
    timings: &UpdaterTimings,
    mut on_progress: impl FnMut(u64, u64) + Send,
) -> std::result::Result<VerifiedBareLinuxRelease, String> {
    let http = ReleaseHttp::new(source, timings.request_timeout);
    let tag = if requested_tag.eq_ignore_ascii_case("latest") {
        match fetch::latest(&http, source, Version::new(0, 0, 0))
            .await
            .map_err(|error| error.to_string())?
        {
            Latest::Newer { tag, .. } => tag,
            Latest::NotNewer => return Err("no stable release was found".to_owned()),
        }
    } else if requested_tag.starts_with('v') {
        requested_tag.to_owned()
    } else {
        format!("v{requested_tag}")
    };
    let manifest_bytes = fetch::read_asset(&http, source, &tag, MANIFEST_FILE, MAX_MANIFEST_BYTES)
        .await
        .map_err(|error| error.to_string())?;
    let sig_bytes = fetch::read_asset(&http, source, &tag, SIGNATURES_FILE, MAX_SIGNATURES_BYTES)
        .await
        .map_err(|error| error.to_string())?;
    let manifest = shaman_release_manifest::verify_signatures(
        &manifest_bytes,
        &sig_bytes,
        &source.trusted_keys,
    )
    .and_then(|verified| verified.parse())
    .map_err(|error| format!("release manifest verification failed: {error}"))?;
    shaman_release_manifest::ensure_requested_release(
        &manifest,
        &RequestedRelease {
            track: ReleaseTrack::Stable,
            tag: &tag,
        },
    )
    .map_err(|error| format!("release manifest did not match `{tag}`: {error}"))?;
    let Some(artifact) = manifest.artifacts.bare.get(target_triple).cloned() else {
        let guidance = install::target_missing(
            InstallKind::Bare,
            &manifest.version.to_string(),
            target_triple,
            &manifest.release_url,
        );
        return Err(guidance.message);
    };

    let staging = tempfile::tempdir()
        .map_err(|error| format!("create temporary staging directory: {error}"))?;
    let archive_path = staging.path().join(artifact.file.filename.as_str());
    fetch::download(
        &http,
        source,
        &tag,
        &artifact.file,
        &archive_path,
        timings.download_idle_timeout,
        &mut on_progress,
    )
    .await
    .map_err(|error| error.to_string())?;

    let unpacked_dir = staging.path().join("unpacked");
    let kind = artifact.archive;
    let binary_bytes = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        unpack::extract(&archive_path, kind, &unpacked_dir)
            .map_err(|error| format!("could not unpack Linux release archive: {error}"))?;
        let payload = unpack::locate(&unpacked_dir, InstallKind::Bare, Platform::Linux)?;
        std::fs::read(&payload.shaman)
            .map_err(|error| format!("could not read unpacked Linux shaman binary: {error}"))
    })
    .await
    .map_err(|error| format!("unpack task failed: {error}"))??;

    Ok(VerifiedBareLinuxRelease {
        version: manifest.version,
        binary_bytes,
    })
}

/// The compile-time Release Track stamped into this build (`SHAMAN_RELEASE_TRACK`),
/// or `None` for non-release / dev builds.
pub(crate) fn release_track() -> Option<&'static str> {
    access::RELEASE_TRACK
}

/// Classifies this executable's update eligibility using ADR-0099's classifier
/// without starting a Server or touching `<data_dir>/updates/`.
pub(crate) fn classify_this_install(release_channel: bool) -> InstallTarget {
    let access = UpdaterAccess::for_this_build();
    let official = access.source_for(release_channel).is_some();
    install::this_install(official)
}
pub(crate) use store::{GivenNotice, StagedRelease, StoredState, UpdateStore};
pub use unpack::smoke_check;

use crate::protocol::SessionTimestamp;
use crate::protocol::update::{
    InstallKind, ManualGuidance, ReleaseNoteEntry, ReleaseNotesResponse, ReleaseSummary,
    UpdateEligibility, UpdateFailurePhase, VerificationSummary,
};

/// The most bytes of `release-notes.json` read, whatever a manifest pins.
const MAX_RELEASE_NOTES_BYTES: u64 = 4 * 1024 * 1024;

/// A release newer than the running one, its manifest verified.
#[derive(Clone, Debug)]
pub(crate) struct DiscoveredRelease {
    pub(crate) version: Version,
    pub(crate) summary: ReleaseSummary,
    /// The verified manifest, and the bytes it and its signatures were verified as; `None` where it is of a schema
    /// this updater cannot read, which is installed by hand.
    pub(crate) verified: Option<VerifiedManifest>,
    /// Why this release must be installed by hand, where it must.
    pub(crate) manual: Option<ManualGuidance>,
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedManifest {
    pub(crate) manifest: Manifest,
    pub(crate) bytes: Vec<u8>,
    pub(crate) signatures: Vec<u8>,
}

impl DiscoveredRelease {
    /// The archive this install takes from it, where it may be staged.
    fn artifact(&self, kind: InstallKind, triple: &str) -> Option<&Artifact> {
        let artifacts = &self.verified.as_ref()?.manifest.artifacts;
        match kind {
            InstallKind::Bare => artifacts.bare.get(triple),
            InstallKind::Desktop => artifacts.desktop.get(triple),
        }
    }
}

/// What a check found.
#[derive(Clone, Debug)]
pub(crate) enum CheckOutcome {
    UpToDate,
    Available(Box<DiscoveredRelease>),
}

/// How staging a release failed, and whether trying it again could mend it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StageFailure {
    pub(crate) phase: UpdateFailurePhase,
    pub(crate) message: String,
    /// The network or the disk failed, rather than the release being refused.
    pub(crate) transient: bool,
}

/// How far staging has come, as it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StageProgress {
    Downloading { received: u64, total: u64 },
    Verifying,
}

/// The updater of one install, under one data directory.
pub(crate) struct Updater {
    access: UpdaterAccess,
    source: Option<ReleaseSource>,
    http: Option<ReleaseHttp>,
    install: InstallTarget,
    /// What is kept under `<data_dir>/updates/`, made only for an install that checks, so a build that follows no
    /// release writes nothing there.
    store: Option<UpdateStore>,
    /// Whether it may write beneath `<data_dir>`: a looking updater only reads what is kept there.
    writes: bool,
    platform: Platform,
}

impl Updater {
    /// The updater of this install, as `access` gives it, under `data_dir`, for a Server or a command on the release
    /// Channel where `release_channel`.
    pub(crate) fn new(
        access: UpdaterAccess,
        data_dir: &Path,
        release_channel: bool,
    ) -> std::io::Result<Self> {
        Self::opening(access, data_dir, release_channel, true)
    }

    /// [`Self::new`] as an updater that only looks: it checks and reads release notes, but makes nothing beneath
    /// `data_dir`, not even the store's directories, keeps no release notes it read, and stages nothing. For `shaman
    /// update --check`, and for `shaman update` until its reader has let it change anything.
    pub(crate) fn looking(access: UpdaterAccess, data_dir: &Path, release_channel: bool) -> Self {
        Self::opening(access, data_dir, release_channel, false)
            .expect("an updater that only looks opens nothing")
    }

    fn opening(
        access: UpdaterAccess,
        data_dir: &Path,
        release_channel: bool,
        writes: bool,
    ) -> std::io::Result<Self> {
        let source = access.source_for(release_channel).cloned();
        let install = match &access.install {
            InstallSource::Posed(install) => install.clone(),
            InstallSource::ThisExecutable => install::this_install(source.is_some()),
        };
        let install = match source {
            Some(_) => install,
            None => InstallTarget {
                eligibility: UpdateEligibility::DevBuild,
                ..install
            },
        };
        let http = source
            .as_ref()
            .filter(|_| install.eligibility.checks())
            .map(|source| ReleaseHttp::new(source, access.timings.request_timeout));
        let store = match http {
            Some(_) if writes => Some(UpdateStore::open(data_dir)?),
            Some(_) => Some(UpdateStore::at(data_dir)),
            None => None,
        };
        Ok(Self {
            store,
            writes,
            access,
            source,
            http,
            install,
            platform: Platform::this(),
        })
    }

    pub(crate) fn install(&self) -> &InstallTarget {
        &self.install
    }

    pub(crate) fn running_version(&self) -> Version {
        self.access.running_version
    }

    pub(crate) fn timings(&self) -> &UpdaterTimings {
        &self.access.timings
    }

    pub(crate) fn store(&self) -> Option<&UpdateStore> {
        self.store.as_ref()
    }

    pub(crate) fn access(&self) -> &UpdaterAccess {
        &self.access
    }

    /// Whether this install asks the network anything at all.
    pub(crate) fn checks(&self) -> bool {
        self.http.is_some()
    }

    fn reach(&self) -> Option<(&ReleaseSource, &ReleaseHttp, &UpdateStore)> {
        Some((
            self.source.as_ref()?,
            self.http.as_ref()?,
            self.store.as_ref()?,
        ))
    }

    /// Whether a release newer than the running one is published, and, where one is, its manifest verified and
    /// what keeps it from being staged here. An up-to-date check downloads nothing.
    pub(crate) async fn check(&self) -> Result<CheckOutcome, FetchError> {
        let Some((source, http, _)) = self.reach() else {
            return Ok(CheckOutcome::UpToDate);
        };
        let running = self.access.running_version;
        let (tag, version) = match fetch::latest(http, source, running).await? {
            Latest::NotNewer => return Ok(CheckOutcome::UpToDate),
            Latest::Newer { tag, version } => (tag, version),
        };
        let bytes =
            fetch::read_asset(http, source, &tag, MANIFEST_FILE, MAX_MANIFEST_BYTES).await?;
        let signatures =
            fetch::read_asset(http, source, &tag, SIGNATURES_FILE, MAX_SIGNATURES_BYTES).await?;
        Ok(CheckOutcome::Available(Box::new(
            self.verify(&tag, version, bytes, signatures)?,
        )))
    }

    /// Verifies the manifest `bytes` of the release `tag` by its `signatures` before reading it, and reads what this
    /// install could take of it.
    fn verify(
        &self,
        tag: &str,
        version: Version,
        bytes: Vec<u8>,
        signatures: Vec<u8>,
    ) -> Result<DiscoveredRelease, FetchError> {
        let source = self
            .source
            .as_ref()
            .expect("only a followed source is verified against");
        let running = self.access.running_version;
        let unparsed = |release_url: String| ReleaseSummary {
            version: version.to_string(),
            tag: tag.to_owned(),
            published_at: None,
            release_url,
        };
        let page = shaman_release_manifest::release_url(tag);
        let parsed =
            shaman_release_manifest::verify_signatures(&bytes, &signatures, &source.trusted_keys)
                .and_then(|verified| verified.parse());
        let manifest = match parsed {
            Ok(manifest) => manifest,
            Err(VerifyError::UnsupportedManifestSchema { .. }) => {
                return Ok(DiscoveredRelease {
                    version,
                    manual: Some(install::updater_too_old(
                        &version.to_string(),
                        &page,
                        self.platform,
                    )),
                    summary: unparsed(page),
                    verified: None,
                });
            }
            Err(error) => return Err(FetchError::Refused(error.to_string())),
        };
        shaman_release_manifest::ensure_requested_release(
            &manifest,
            &RequestedRelease {
                track: ReleaseTrack::Stable,
                tag,
            },
        )
        .map_err(|error| FetchError::Refused(error.to_string()))?;
        let summary = ReleaseSummary {
            version: manifest.version.to_string(),
            tag: manifest.tag.clone(),
            published_at: timestamp_of(&manifest.published_at),
            release_url: manifest.release_url.clone(),
        };
        let manual = match shaman_release_manifest::ensure_installable_over(&manifest, running) {
            Ok(()) => None,
            Err(VerifyError::UpdaterTooOld { .. }) => Some(install::updater_too_old(
                &manifest.version.to_string(),
                &manifest.release_url,
                self.platform,
            )),
            Err(error) => return Err(FetchError::Refused(error.to_string())),
        };
        let mut release = DiscoveredRelease {
            version: manifest.version,
            summary,
            verified: Some(VerifiedManifest {
                manifest,
                bytes,
                signatures,
            }),
            manual,
        };
        if release.manual.is_none() {
            release.manual =
                install::guidance_for(&self.install.eligibility, &release.summary.release_url);
        }
        if release.manual.is_none()
            && release
                .artifact(self.install.kind, &self.access.target_triple)
                .is_none()
        {
            release.manual = Some(install::target_missing(
                self.install.kind,
                &release.summary.version,
                &self.access.target_triple,
                &release.summary.release_url,
            ));
        }
        Ok(release)
    }

    /// The release staged before, as `staged` records it, its manifest verified again from what was kept of it;
    /// `None` where it is gone or no longer verifies.
    pub(crate) fn restore(&self, staged: &StagedRelease) -> Option<DiscoveredRelease> {
        let (_, _, store) = self.reach()?;
        let directory = store.staged_path(staged.version);
        let bytes = std::fs::read(directory.join(MANIFEST_FILE)).ok()?;
        let signatures = std::fs::read(directory.join(SIGNATURES_FILE)).ok()?;
        if !staged.shaman.is_file() {
            return None;
        }
        let release = self
            .verify(&staged.release.tag, staged.version, bytes, signatures)
            .ok()?;
        release.manual.is_none().then_some(release)
    }

    /// Downloads `release`'s archive for this install, verifies it as it arrives against the signed manifest,
    /// unpacks it, holds what it holds to the release's signature on macOS, and runs its `shaman --version`,
    /// keeping it all under `staged/<version>/`. What is kept of a release that failed is removed.
    pub(crate) async fn stage(
        &self,
        release: &DiscoveredRelease,
        mut progress: impl FnMut(StageProgress) + Send,
    ) -> Result<StagedRelease, StageFailure> {
        let failure = |phase, message: String, transient| StageFailure {
            phase,
            message,
            transient,
        };
        let (Some((source, http, store)), Some(verified)) =
            (self.reach(), release.verified.as_ref())
        else {
            return Err(failure(
                UpdateFailurePhase::Stage,
                "this install stages no update".to_owned(),
                false,
            ));
        };
        if !self.writes {
            return Err(failure(
                UpdateFailurePhase::Stage,
                "an updater that only looks stages nothing".to_owned(),
                false,
            ));
        }
        if !self.install.eligibility.stages() || release.manual.is_some() {
            return Err(failure(
                UpdateFailurePhase::Stage,
                "this update must be installed by hand".to_owned(),
                false,
            ));
        }
        let artifact = release
            .artifact(self.install.kind, &self.access.target_triple)
            .expect("a release with no archive for this install is installed by hand");
        let disk =
            |error: std::io::Error| failure(UpdateFailurePhase::Stage, error.to_string(), true);
        let version = release.version;
        let directory = {
            let store = store.clone();
            tokio::task::spawn_blocking(move || store.staged_dir(version, true))
                .await
                .map_err(std::io::Error::other)
                .and_then(|made| made)
                .map_err(disk)?
        };
        let outcome = async {
            tokio::fs::write(directory.join(MANIFEST_FILE), &verified.bytes)
                .await
                .map_err(disk)?;
            tokio::fs::write(directory.join(SIGNATURES_FILE), &verified.signatures)
                .await
                .map_err(disk)?;
            let archive = directory.join(artifact.file.filename.as_str());
            fetch::download(
                http,
                source,
                &release.summary.tag,
                &artifact.file,
                &archive,
                self.access.timings.download_idle_timeout,
                |received, total| progress(StageProgress::Downloading { received, total }),
            )
            .await
            .map_err(|error| match error {
                FetchError::Transient(message) => {
                    failure(UpdateFailurePhase::Download, message, true)
                }
                FetchError::Invalid(message) | FetchError::Refused(message) => {
                    failure(UpdateFailurePhase::Verify, message, false)
                }
            })?;
            progress(StageProgress::Verifying);
            let unpacked = directory.join("unpacked");
            let kind = self.install.kind;
            let platform = self.platform;
            let archive_kind = artifact.archive;
            let payload = tokio::task::spawn_blocking(move || {
                unpack::extract(&archive, archive_kind, &unpacked)
                    .map_err(|error| format!("could not unpack the update: {error}"))?;
                unpack::locate(&unpacked, kind, platform)
            })
            .await
            .map_err(|error| failure(UpdateFailurePhase::Extract, error.to_string(), false))?
            .map_err(|message| failure(UpdateFailurePhase::Extract, message, false))?;
            let code_signature = self.verify_code(&payload).await?;
            match &self.access.checks.smoke {
                SmokeCheck::RunVersion => {
                    unpack::smoke_check(&payload.shaman, release.version).await
                }
                SmokeCheck::Posed(answer) => answer.clone(),
            }
            .map_err(|message| failure(UpdateFailurePhase::SmokeCheck, message, false))?;
            Ok(StagedRelease {
                version: release.version,
                release: release.summary.clone(),
                staged_at: now(),
                checks: VerificationSummary {
                    manifest_signature: true,
                    archive_digest: true,
                    code_signature,
                    smoke_check: true,
                },
                install_kind: kind,
                payload_root: payload.root,
                shaman: payload.shaman,
            })
        }
        .await;
        if outcome.is_err() {
            // What failed is removed; the release notes read of it are kept.
            let store = store.clone();
            let _ = tokio::task::spawn_blocking(move || store.clear_staged(version)).await;
        }
        outcome
    }

    /// The size of the archive this install would download of `release`, where it would download one.
    pub(crate) fn archive_size(&self, release: &DiscoveredRelease) -> Option<u64> {
        release
            .artifact(self.install.kind, &self.access.target_triple)
            .map(|artifact| artifact.file.size)
    }

    /// Holds `payload` to the release's code signature where this build checks one, answering whether it did.
    #[cfg(target_os = "macos")]
    async fn verify_code(&self, payload: &unpack::Payload) -> Result<Option<bool>, StageFailure> {
        let Some(requirements) = self.access.checks.code_signature.clone() else {
            return Ok(None);
        };
        let payload = payload.clone();
        let kind = self.install.kind;
        tokio::task::spawn_blocking(move || codesign::verify(&payload, kind, &requirements))
            .await
            .map_err(|error| error.to_string())
            .and_then(|verified| verified)
            .map(|()| Some(true))
            .map_err(|message| StageFailure {
                phase: UpdateFailurePhase::Verify,
                message,
                transient: false,
            })
    }

    #[cfg(not(target_os = "macos"))]
    async fn verify_code(&self, _payload: &unpack::Payload) -> Result<Option<bool>, StageFailure> {
        Ok(None)
    }

    /// The notes of every release from the running one, not included, to `release`, newest first: read from the
    /// staged release's directory where they were kept, and otherwise downloaded, held to the digest and size the
    /// signed manifest pins, and kept there.
    pub(crate) async fn release_notes(
        &self,
        release: &DiscoveredRelease,
    ) -> Result<ReleaseNotesResponse, FetchError> {
        let running = self.access.running_version;
        let compare_url = compare_url(running, &release.summary.tag);
        let (Some((source, http, store)), Some(verified)) =
            (self.reach(), release.verified.as_ref())
        else {
            return Ok(ReleaseNotesResponse {
                entries: Vec::new(),
                release_url: release.summary.release_url.clone(),
                compare_url,
                truncated: true,
            });
        };
        let pinned = &verified.manifest.release_notes;
        let cache = store.notes_cache(release.version);
        let cached = tokio::fs::read(&cache)
            .await
            .ok()
            .filter(|bytes| pinned.check_bytes(bytes).is_ok());
        let bytes = match cached {
            Some(bytes) => bytes,
            None => {
                let cap = pinned.size.min(MAX_RELEASE_NOTES_BYTES) as usize;
                let bytes =
                    fetch::read_asset(http, source, &release.summary.tag, RELEASE_NOTES_FILE, cap)
                        .await?;
                pinned.check_bytes(&bytes).map_err(|mismatch| {
                    FetchError::Refused(format!("{RELEASE_NOTES_FILE} {mismatch}"))
                })?;
                // Kept where the release is staged, made for them where it is not, so a check-only or manual install
                // reads them once; by an updater that writes.
                let (store, version) = (store.clone(), release.version);
                let writes = self.writes;
                let made = tokio::task::spawn_blocking(move || {
                    writes.then(|| store.staged_dir(version, false))
                })
                .await;
                if matches!(made, Ok(Some(Ok(_))))
                    && let Err(error) = tokio::fs::write(&cache, &bytes).await
                {
                    tracing::debug!("the release notes could not be kept: {error}");
                }
                bytes
            }
        };
        let notes: ReleaseNotes = serde_json::from_slice(&bytes).map_err(|error| {
            FetchError::Refused(format!("{RELEASE_NOTES_FILE} is malformed: {error}"))
        })?;
        notes
            .validate()
            .map_err(|error| FetchError::Refused(format!("{RELEASE_NOTES_FILE} {error}")))?;
        Ok(filtered_notes(&notes, running, release, compare_url))
    }
}

/// Where the changes from the release `running` to the release tagged `tag` are compared, for notes that do not say
/// them all.
pub(crate) fn compare_url(running: Version, tag: &str) -> String {
    format!(
        "https://github.com/{}/compare/{}...{tag}",
        shaman_release_manifest::REPOSITORY,
        running.tag(),
    )
}

/// The entries of `notes` newer than `running` and no newer than `release`, newest first, and whether releases
/// between them are missing, as they are once the notes, as many as a release carries, reach back no further.
fn filtered_notes(
    notes: &ReleaseNotes,
    running: Version,
    release: &DiscoveredRelease,
    compare_url: String,
) -> ReleaseNotesResponse {
    let mut entries: Vec<_> = notes
        .releases
        .iter()
        .filter(|entry| entry.version > running && entry.version <= release.version)
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.version));
    let reaches_back = notes.releases.iter().any(|entry| entry.version <= running);
    let truncated =
        !reaches_back && notes.releases.len() >= shaman_release_manifest::MAX_RELEASE_NOTES;
    ReleaseNotesResponse {
        entries: entries
            .into_iter()
            .map(|entry| ReleaseNoteEntry {
                version: entry.version.to_string(),
                tag: entry.tag.clone(),
                published_at: timestamp_of(&entry.published_at),
                markdown: entry.markdown.clone(),
            })
            .collect(),
        release_url: release.summary.release_url.clone(),
        compare_url,
        truncated,
    }
}

/// Now, as the updater records times.
pub(crate) fn now() -> SessionTimestamp {
    SessionTimestamp::now()
}

/// `moment` from now, as the updater records times.
pub(crate) fn from_now(moment: std::time::Duration) -> SessionTimestamp {
    let millis = u64::try_from(moment.as_millis()).unwrap_or(u64::MAX);
    SessionTimestamp(now().0.saturating_add(millis))
}

/// The moment a release document's UTC ISO 8601 `text` names, where it names one.
fn timestamp_of(text: &str) -> Option<SessionTimestamp> {
    let moment =
        time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).ok()?;
    u64::try_from(moment.unix_timestamp_nanos() / 1_000_000)
        .ok()
        .map(SessionTimestamp)
}

/// Spawns `exe __apply-update --handoff <handoff>`, detached from the Server so it outlives it, with no console on
/// Windows and none of the Server's standard streams, answering what resolves once it exits.
pub(crate) fn spawn_apply_helper(exe: &Path, handoff: &Path) -> std::io::Result<HelperExit> {
    let mut child = shaman_managed_client::apply_helper::spawn(exe, handoff)?;
    Ok(Box::pin(async move {
        let _ = tokio::task::spawn_blocking(move || child.wait()).await;
    }))
}

/// This executable's install as it is classified, as a build that follows no release.
pub(crate) fn this_install_unchecked() -> InstallTarget {
    install::this_install(false)
}

/// The executable an apply helper is run from: this one, the currently installed and known-good `shaman`.
pub(crate) fn helper_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(dunce::canonicalize(&exe).unwrap_or(exe))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes(versions: &[&str]) -> ReleaseNotes {
        ReleaseNotes {
            schema_version: 1,
            product: "shaman".to_owned(),
            track: "stable".to_owned(),
            releases: versions
                .iter()
                .map(|version| shaman_release_manifest::ReleaseNoteEntry {
                    version: version.parse().unwrap(),
                    tag: format!("v{version}"),
                    published_at: "2026-12-04T15:00:00Z".to_owned(),
                    markdown: format!("notes of {version}"),
                })
                .collect(),
        }
    }

    fn release(version: &str) -> DiscoveredRelease {
        DiscoveredRelease {
            version: version.parse().unwrap(),
            summary: ReleaseSummary {
                version: version.to_owned(),
                tag: format!("v{version}"),
                published_at: None,
                release_url: format!("https://example.invalid/v{version}"),
            },
            verified: None,
            manual: None,
        }
    }

    #[test]
    fn notes_cover_what_lies_between_the_running_release_and_the_target_newest_first() {
        let filtered = filtered_notes(
            &notes(&["0.5.4", "0.5.3", "0.5.2", "0.5.1", "0.5.0"]),
            "0.5.0".parse().unwrap(),
            &release("0.5.3"),
            "compare".to_owned(),
        );
        let versions: Vec<_> = filtered
            .entries
            .iter()
            .map(|entry| entry.version.as_str())
            .collect();
        assert_eq!(versions, ["0.5.3", "0.5.2", "0.5.1"]);
        assert!(!filtered.truncated);
    }

    #[test]
    fn a_documents_moment_is_read_as_milliseconds_since_the_epoch() {
        assert_eq!(
            timestamp_of("1970-01-01T00:00:01Z"),
            Some(SessionTimestamp(1000))
        );
        assert_eq!(timestamp_of("not a moment"), None);
    }

    #[test]
    fn notes_that_stop_short_of_the_running_release_say_they_are_truncated() {
        let many: Vec<String> = (1..=20).rev().map(|patch| format!("0.6.{patch}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let filtered = filtered_notes(
            &notes(&many),
            "0.5.0".parse().unwrap(),
            &release("0.6.20"),
            "c".to_owned(),
        );
        assert_eq!(filtered.entries.len(), 20);
        assert!(filtered.truncated);
        let few = filtered_notes(
            &notes(&["0.6.1"]),
            "0.5.0".parse().unwrap(),
            &release("0.6.1"),
            "c".to_owned(),
        );
        assert!(!few.truncated, "a short history is the whole of it");
    }
}
