//! The documents a release carries beside its archives: `manifest.json`, which names every archive an updater may
//! install by digest and size, and `release-notes.json`, the notes of the last stable releases, which the manifest
//! pins the same way.
//!
//! Every file either names is a relative filename, resolved by a Client strictly under the release's own download
//! URL, and the one URL a manifest names, its `release_url`, must be its own release's page on GitHub, so a manifest
//! can never send a download or a reader to another host.

use std::{collections::BTreeMap, fmt, io::Read, path::Path};

use ring::digest;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{Version, hex};

/// The one `schema_version` this build reads, of both documents.
pub const SCHEMA_VERSION: u32 = 1;

/// The `product` both documents name.
pub const PRODUCT: &str = "shaman";

/// The repository every release is published on.
pub const REPOSITORY: &str = "jake-tucker/shaman";

/// How many stable releases `release-notes.json` carries at most, newest first.
pub const MAX_RELEASE_NOTES: usize = 20;

/// The release tag's page on GitHub, which a manifest names as its `release_url`.
pub fn release_url(tag: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/tag/{tag}")
}

/// The URL every filename a release's manifest names is resolved under.
pub fn download_base(tag: &str) -> String {
    format!("https://github.com/{REPOSITORY}/releases/download/{tag}/")
}

/// The release track a release is published on. Only `stable` is published so far; the manifest spells its track as
/// a string so a build refuses another by name rather than failing to read the manifest at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReleaseTrack {
    Stable,
}

impl ReleaseTrack {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Stable => "stable",
        }
    }
}

impl fmt::Display for ReleaseTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `manifest.json`, version 1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub product: String,
    pub track: String,
    pub version: Version,
    pub tag: String,
    /// When the release was tagged, as UTC ISO 8601 to the second, like `2026-12-04T15:00:00Z`.
    pub published_at: String,
    /// The oldest updater that can apply this release automatically; an older one sends its user to a manual
    /// upgrade instead.
    pub minimum_updater_version: Option<Version>,
    /// The release's page on GitHub, exactly [`release_url`] of its tag.
    pub release_url: String,
    pub release_notes: FileRef,
    pub artifacts: Artifacts,
}

/// The archives a release carries for each target triple.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifacts {
    /// Bare `shaman`, for every target.
    pub bare: BTreeMap<String, Artifact>,
    /// The desktop app, only as the archive an updater installs (`.zip` on macOS and Windows, `.tar.gz` on Linux):
    /// the macOS `.dmg` stays on the release for a person to download, and is never named here.
    pub desktop: BTreeMap<String, Artifact>,
}

impl Artifacts {
    /// Every archive named, bare `shaman`'s first.
    pub fn iter(&self) -> impl Iterator<Item = &Artifact> {
        self.bare.values().chain(self.desktop.values())
    }
}

/// A file a manifest pins by digest and size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub filename: RelativeFilename,
    pub sha256: Sha256,
    pub size: u64,
}

/// An archive a manifest pins by digest and size, and the kind of archive it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    #[serde(flatten)]
    pub file: FileRef,
    pub archive: ArchiveKind,
}

/// The kinds of archive an updater can unpack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArchiveKind {
    #[serde(rename = "zip")]
    Zip,
    #[serde(rename = "tar.gz")]
    TarGz,
}

impl ArchiveKind {
    /// The extension a filename of this kind ends with, its dot included.
    pub fn extension(&self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::TarGz => ".tar.gz",
        }
    }
}

/// Why a document was refused after it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidDocument {
    WrongProduct(String),
    TagNotVersion {
        tag: String,
        version: Version,
    },
    ArchiveNotKind {
        filename: String,
        archive: ArchiveKind,
    },
    TooManyReleaseNotes(usize),
    ReleaseNotesOutOfOrder,
    UnsupportedSchema(u32),
    WrongReleaseUrl(String),
    NotUtcTimestamp(String),
}

impl fmt::Display for InvalidDocument {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongProduct(product) => write!(f, "names product {product:?}, not {PRODUCT:?}"),
            Self::TagNotVersion { tag, version } => {
                write!(
                    f,
                    "names tag {tag:?} for version {version}, whose tag is v{version}"
                )
            }
            Self::ArchiveNotKind { filename, archive } => write!(
                f,
                "names {filename:?} as a {archive:?} archive, which ends {}",
                archive.extension()
            ),
            Self::TooManyReleaseNotes(count) => {
                write!(
                    f,
                    "carries the notes of {count} releases, more than {MAX_RELEASE_NOTES}"
                )
            }
            Self::ReleaseNotesOutOfOrder => {
                f.write_str("lists its releases other than newest first")
            }
            Self::WrongReleaseUrl(url) => {
                write!(
                    f,
                    "names release_url {url:?}, which is not its own release's page"
                )
            }
            Self::NotUtcTimestamp(text) => {
                write!(
                    f,
                    "names {text:?} as a time, not UTC ISO 8601 like 2026-12-04T15:00:00Z"
                )
            }
            Self::UnsupportedSchema(version) => {
                write!(f, "is schema_version {version}, not {SCHEMA_VERSION}")
            }
        }
    }
}

impl std::error::Error for InvalidDocument {}

impl Manifest {
    /// Holds what a manifest says of itself together, whatever release a Client asked for: its product, that its
    /// tag names its version, and that each archive is the kind it says. Its filenames were held to being relative
    /// as they were read.
    pub fn validate(&self) -> Result<(), InvalidDocument> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(InvalidDocument::UnsupportedSchema(self.schema_version));
        }
        if self.product != PRODUCT {
            return Err(InvalidDocument::WrongProduct(self.product.clone()));
        }
        if self.tag != self.version.tag() {
            return Err(InvalidDocument::TagNotVersion {
                tag: self.tag.clone(),
                version: self.version,
            });
        }
        if self.release_url != release_url(&self.tag) {
            return Err(InvalidDocument::WrongReleaseUrl(self.release_url.clone()));
        }
        require_utc_timestamp(&self.published_at)?;
        for artifact in self.artifacts.iter() {
            let filename = artifact.file.filename.as_str();
            if !filename.ends_with(artifact.archive.extension()) {
                return Err(InvalidDocument::ArchiveNotKind {
                    filename: filename.to_owned(),
                    archive: artifact.archive,
                });
            }
        }
        Ok(())
    }
}

/// `release-notes.json`, version 1: the notes of the last [`MAX_RELEASE_NOTES`] stable releases, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNotes {
    pub schema_version: u32,
    pub product: String,
    pub track: String,
    pub releases: Vec<ReleaseNoteEntry>,
}

/// One release's notes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNoteEntry {
    pub version: Version,
    pub tag: String,
    pub published_at: String,
    pub markdown: String,
}

impl ReleaseNotes {
    /// Holds the notes together: their product, at most [`MAX_RELEASE_NOTES`] releases, newest first, each named by
    /// its own tag.
    pub fn validate(&self) -> Result<(), InvalidDocument> {
        if self.schema_version != SCHEMA_VERSION {
            return Err(InvalidDocument::UnsupportedSchema(self.schema_version));
        }
        if self.product != PRODUCT {
            return Err(InvalidDocument::WrongProduct(self.product.clone()));
        }
        if self.releases.len() > MAX_RELEASE_NOTES {
            return Err(InvalidDocument::TooManyReleaseNotes(self.releases.len()));
        }
        if self
            .releases
            .windows(2)
            .any(|pair| pair[0].version <= pair[1].version)
        {
            return Err(InvalidDocument::ReleaseNotesOutOfOrder);
        }
        for entry in &self.releases {
            if entry.tag != entry.version.tag() {
                return Err(InvalidDocument::TagNotVersion {
                    tag: entry.tag.clone(),
                    version: entry.version,
                });
            }
            require_utc_timestamp(&entry.published_at)?;
        }
        Ok(())
    }
}

/// Holds `text` to UTC ISO 8601 to the second, `YYYY-MM-DDTHH:MM:SSZ`, as a release's `published_at` is spelled.
fn require_utc_timestamp(text: &str) -> Result<(), InvalidDocument> {
    let bytes = text.as_bytes();
    let refuse = || Err(InvalidDocument::NotUtcTimestamp(text.to_owned()));
    if bytes.len() != 20 {
        return refuse();
    }
    let number = |range: std::ops::Range<usize>| -> Option<u32> {
        let part = &bytes[range];
        part.iter().all(u8::is_ascii_digit).then(|| {
            part.iter()
                .fold(0, |value, digit| value * 10 + u32::from(digit - b'0'))
        })
    };
    let separators = [
        (4, b'-'),
        (7, b'-'),
        (10, b'T'),
        (13, b':'),
        (16, b':'),
        (19, b'Z'),
    ];
    if separators.iter().any(|&(at, byte)| bytes[at] != byte) {
        return refuse();
    }
    let fields = (
        number(0..4),
        number(5..7),
        number(8..10),
        number(11..13),
        number(14..16),
        number(17..19),
    );
    let (Some(_), Some(month), Some(day), Some(hour), Some(minute), Some(second)) = fields else {
        return refuse();
    };
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return refuse();
    }
    Ok(())
}

/// A filename resolved under a release's download URL: ASCII letters, digits, `.`, `_`, `+` and `-` only, never
/// starting with `.` and never holding `..`. So it holds no `/` or `\`, no URI scheme, drive or port (no `:`), and
/// nothing a URL would read as a query, fragment or escape, and cannot leave the directory it is resolved in.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelativeFilename(String);

/// Why a filename was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidFilename {
    pub filename: String,
    pub reason: &'static str,
}

impl fmt::Display for InvalidFilename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a relative filename: {}",
            self.filename, self.reason
        )
    }
}

impl std::error::Error for InvalidFilename {}

/// The longest filename taken, well past any a release names.
const MAX_FILENAME_LEN: usize = 255;

impl RelativeFilename {
    pub fn new(filename: impl Into<String>) -> Result<Self, InvalidFilename> {
        let filename = filename.into();
        let refuse = |reason| {
            Err(InvalidFilename {
                filename: filename.clone(),
                reason,
            })
        };
        if filename.is_empty() {
            return refuse("it is empty");
        }
        if filename.len() > MAX_FILENAME_LEN {
            return refuse("it is too long");
        }
        if filename.contains('/') || filename.contains('\\') {
            return refuse("it holds a path separator");
        }
        if filename.contains(':') {
            return refuse("it holds a URI scheme or drive");
        }
        if filename.contains("..") {
            return refuse("it holds `..`");
        }
        if filename.starts_with('.') {
            return refuse("it starts with `.`");
        }
        if !filename
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'))
        {
            return refuse(
                "it holds a character other than ASCII letters, digits, `.`, `_`, `+` and `-`",
            );
        }
        Ok(Self(filename))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RelativeFilename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for RelativeFilename {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl Serialize for RelativeFilename {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RelativeFilename {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// A SHA-256 digest, spelled as 64 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Sha256(pub [u8; 32]);

impl Sha256 {
    pub fn of(bytes: &[u8]) -> Self {
        Self::from_digest(digest::digest(&digest::SHA256, bytes))
    }

    /// The digest and byte size of what `reader` reads to its end.
    pub fn of_reader(mut reader: impl Read) -> std::io::Result<(Self, u64)> {
        let mut context = digest::Context::new(&digest::SHA256);
        let mut buffer = vec![0u8; 64 * 1024];
        let mut size = 0u64;
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            context.update(&buffer[..read]);
            size += read as u64;
        }
        Ok((Self::from_digest(context.finish()), size))
    }

    /// The digest and byte size of the file at `path`.
    pub fn of_file(path: &Path) -> std::io::Result<(Self, u64)> {
        Self::of_reader(std::fs::File::open(path)?)
    }

    /// The digest as 64 lowercase hex characters, or `None` where `text` is anything else.
    pub fn parse(text: &str) -> Option<Self> {
        hex::decode::<32>(text.as_bytes()).map(Self)
    }

    fn from_digest(digest: digest::Digest) -> Self {
        let mut bytes = [0u8; 32];
        bytes.copy_from_slice(digest.as_ref());
        Self(bytes)
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(&self.0))
    }
}

impl fmt::Debug for Sha256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({self})")
    }
}

impl Serialize for Sha256 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Sha256 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "{text:?} is not a SHA-256 digest in 64 lowercase hex characters"
            ))
        })
    }
}

/// How a file differs from what a manifest pins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DigestMismatch {
    Size { expected: u64, actual: u64 },
    Sha256 { expected: Sha256, actual: Sha256 },
}

impl fmt::Display for DigestMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size { expected, actual } => {
                write!(f, "is {actual} bytes, not the {expected} pinned")
            }
            Self::Sha256 { expected, actual } => {
                write!(f, "has SHA-256 {actual}, not the {expected} pinned")
            }
        }
    }
}

impl std::error::Error for DigestMismatch {}

impl FileRef {
    /// Holds a digest and size, as read of a file, to what this pins.
    pub fn check(&self, sha256: Sha256, size: u64) -> Result<(), DigestMismatch> {
        if size != self.size {
            return Err(DigestMismatch::Size {
                expected: self.size,
                actual: size,
            });
        }
        if sha256 != self.sha256 {
            return Err(DigestMismatch::Sha256 {
                expected: self.sha256,
                actual: sha256,
            });
        }
        Ok(())
    }

    /// Holds `bytes` to what this pins.
    pub fn check_bytes(&self, bytes: &[u8]) -> Result<(), DigestMismatch> {
        self.check(Sha256::of(bytes), bytes.len() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_published_at_is_utc_iso_8601_to_the_second() {
        assert_eq!(require_utc_timestamp("2026-12-04T15:00:00Z"), Ok(()));
        for text in [
            "",
            "2026-12-04",
            "2026-12-04T15:00:00",
            "2026-12-04T15:00:00+00:00",
            "2026-12-04T15:00:00.5Z",
            "2026-13-04T15:00:00Z",
            "2026-12-00T15:00:00Z",
            "2026-12-04T24:00:00Z",
            "2026-12-04 15:00:00Z",
            "2026-1a-04T15:00:00Z",
        ] {
            assert!(require_utc_timestamp(text).is_err(), "{text:?} was taken");
        }
    }

    #[test]
    fn takes_a_release_archives_filename() {
        for filename in [
            "shaman-v0.5.3-aarch64-apple-darwin.tar.gz",
            "shaman-desktop-v0.5.3-x86_64-pc-windows-msvc.zip",
            "release-notes.json",
            "a+b_c-d.e",
        ] {
            assert_eq!(RelativeFilename::new(filename).unwrap().as_str(), filename);
        }
    }

    #[test]
    fn refuses_any_filename_that_could_leave_the_release() {
        for filename in [
            "",
            "/etc/passwd",
            "dir/file.zip",
            "dir\\file.zip",
            "..",
            "../shaman.zip",
            "..\\shaman.zip",
            "shaman..zip",
            "https://evil.example/shaman.zip",
            "https:shaman.zip",
            "file:shaman.zip",
            "C:shaman.zip",
            "//evil.example/shaman.zip",
            ".hidden",
            "shaman.zip?x=1",
            "shaman.zip#frag",
            "%2e%2e%2fshaman.zip",
            "sha man.zip",
            "shaman\u{0}.zip",
            "shamañ.zip",
        ] {
            assert!(
                RelativeFilename::new(filename).is_err(),
                "{filename:?} was taken"
            );
        }
        assert!(RelativeFilename::new("a".repeat(256)).is_err());
    }

    #[test]
    fn a_filename_is_refused_as_it_is_read() {
        let error = serde_json::from_str::<FileRef>(&format!(
            r#"{{"filename":"../x.json","sha256":"{}","size":1}}"#,
            "ab".repeat(32)
        ))
        .unwrap_err();
        assert!(
            error.to_string().contains("not a relative filename"),
            "{error}"
        );
    }

    #[test]
    fn a_digest_is_only_ever_64_lowercase_hex_characters() {
        let digest = Sha256::of(b"shaman");
        let spelled = digest.to_string();
        assert_eq!(spelled.len(), 64);
        assert_eq!(Sha256::parse(&spelled), Some(digest));
        assert_eq!(Sha256::parse(&spelled.to_uppercase()), None);
        assert_eq!(Sha256::parse(&spelled[1..]), None);
    }

    #[test]
    fn a_file_is_held_to_its_pinned_size_and_digest() {
        let pinned = FileRef {
            filename: RelativeFilename::new("release-notes.json").unwrap(),
            sha256: Sha256::of(b"notes"),
            size: 5,
        };
        assert_eq!(pinned.check_bytes(b"notes"), Ok(()));
        assert!(matches!(
            pinned.check_bytes(b"notes!"),
            Err(DigestMismatch::Size {
                expected: 5,
                actual: 6
            })
        ));
        assert!(matches!(
            pinned.check_bytes(b"NOTES"),
            Err(DigestMismatch::Sha256 { .. })
        ));
    }

    #[test]
    fn digests_a_reader_in_pieces_as_it_would_the_whole() {
        let bytes = vec![0x5a; 200 * 1024 + 7];
        assert_eq!(
            Sha256::of_reader(bytes.as_slice()).unwrap(),
            (Sha256::of(&bytes), bytes.len() as u64)
        );
    }
}
