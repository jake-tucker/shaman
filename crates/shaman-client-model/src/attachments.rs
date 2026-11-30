//! What names a Client's asks about Attachments, so each answer reaches what
//! asked for it: a paste read from the host clipboard, a check of whether a
//! recalled Prompt's Attachments are still stored, and a thumbnail fetched to
//! draw one by. The runtime carries each ask out and hands its answer back
//! under the same name.
//!
//! Also holds the client-side limits, magic-byte sniffing, refusal wording,
//! and path/text helpers shared across Clients for attaching pictures and
//! handling dropped or pasted files.

use std::path::Path;

use shaman_protocol::MAX_ATTACHMENT_BYTES;

/// The most Attachments one Prompt may carry (matching the Server's cap).
pub const MAX_ATTACHMENTS_PER_PROMPT: usize = 10;

/// How many leading bytes suffice to identify a PNG, JPEG, GIF, or WebP image
/// by its magic signature.
pub const IMAGE_SNIFF_BYTES: usize = 12;

/// Whether `head` begins with the magic signature of one of the four image
/// formats Shaman admits as Attachments (PNG, JPEG, GIF, WebP).
pub fn is_supported_image_magic(head: &[u8]) -> bool {
    head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"GIF87a")
        || head.starts_with(b"GIF89a")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
}

/// Whether `path` carries a file extension associated with one of the four
/// admitted image formats (used only for drag-hover hints before drop; actual
/// drops always sniff file bytes via [`is_supported_image_magic`]).
pub fn is_supported_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("png")
                || ext.eq_ignore_ascii_case("jpg")
                || ext.eq_ignore_ascii_case("jpeg")
                || ext.eq_ignore_ascii_case("gif")
                || ext.eq_ignore_ascii_case("webp")
        })
}

/// Refusal wording when a draft already holds or is uploading the maximum
/// number of Attachments.
pub fn too_many_attachments_message() -> String {
    format!("A prompt may carry at most {MAX_ATTACHMENTS_PER_PROMPT} attachments")
}

/// Refusal wording when an image exceeds [`MAX_ATTACHMENT_BYTES`], matching the
/// Server's rounding-up tenths MiB format.
pub fn image_too_large_message(byte_length: Option<usize>) -> String {
    match byte_length {
        Some(length) => format!(
            "An image may be at most {}, and this one is {}",
            mebibytes_ceil(MAX_ATTACHMENT_BYTES),
            mebibytes_ceil(length)
        ),
        None => format!(
            "An image may be at most {}",
            mebibytes_ceil(MAX_ATTACHMENT_BYTES)
        ),
    }
}

/// Refusal wording when a non-image file is dropped or pasted toward a Remote
/// Server (where a local file path means nothing).
pub fn remote_file_path_refusal(remote: &str) -> String {
    format!("Local file paths can't be added to a prompt on {remote}")
}

/// Formats a local file path for insertion into a draft, quoting it in double
/// quotes when it contains whitespace or quotes so it stays one token.
pub fn format_file_path_for_draft(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.chars().any(|ch| ch.is_whitespace() || ch == '"') {
        let escaped = raw.replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        raw.into_owned()
    }
}

/// Normalizes CRLF and lone CR line breaks in pasted text to `\n`.
pub fn normalize_pasted_text(text: &str) -> String {
    if !text.contains('\r') {
        return text.to_owned();
    }
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// A byte length in mebibytes rounded up to the nearest tenth so a length over
/// a cap never reads as the cap itself (matching the Server's formatting).
fn mebibytes_ceil(bytes: usize) -> String {
    let tenths = bytes.saturating_mul(10).div_ceil(1024 * 1024);
    match tenths % 10 {
        0 => format!("{} MiB", tenths / 10),
        tenth => format!("{}.{tenth} MiB", tenths / 10),
    }
}

/// One paste from the host clipboard, followed from the read a Client asks
/// for to the upload an image goes on to, so each answer reaches the draft
/// it was asked for.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PasteId(u64);

impl PasteId {
    /// The paste after this one.
    pub fn after(self) -> Self {
        Self(self.0 + 1)
    }
}

impl Default for PasteId {
    fn default() -> Self {
        Self(1)
    }
}

/// What reading the host clipboard for a paste found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClipboardRead {
    /// An image, already encoded as PNG on this client.
    Image { png: Vec<u8> },
    /// Text, which pastes as a bracketed paste of it would.
    Text(String),
    /// Neither an image nor text.
    Empty,
    /// An image in a format that cannot be attached, named as readers know it.
    Unsupported { format: String },
    /// The clipboard could not be read, and why.
    Failed { reason: String },
}

/// Which fetch a thumbnail answers. A reply is taken only by the fetch that
/// asked for it, so one asked for before the cache was dropped and filled
/// again never lands in the place of the fetch that replaced it.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ThumbnailRequest(u64);

impl ThumbnailRequest {
    /// The `sequence`th fetch a Client asked for, which no other is.
    pub const fn numbered(sequence: u64) -> Self {
        Self(sequence)
    }
}

/// One check of whether a recall's Attachments are still stored, so its
/// answer reaches the draft it was asked for.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AttachmentCheckId(u64);

impl AttachmentCheckId {
    /// The check after this one.
    pub fn after(self) -> Self {
        Self(self.0 + 1)
    }
}

impl Default for AttachmentCheckId {
    fn default() -> Self {
        Self(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_the_four_supported_image_formats_and_rejects_others() {
        assert!(is_supported_image_magic(b"\x89PNG\r\n\x1a\n0000"));
        assert!(is_supported_image_magic(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(is_supported_image_magic(b"GIF87a000000"));
        assert!(is_supported_image_magic(b"GIF89a000000"));
        assert!(is_supported_image_magic(b"RIFF\x24\x00\x00\x00WEBP"));

        assert!(!is_supported_image_magic(b""));
        assert!(!is_supported_image_magic(b"%PDF-1.7"));
        assert!(!is_supported_image_magic(b"RIFF\x24\x00\x00\x00WAVE"));
        assert!(!is_supported_image_magic(b"<svg></svg>"));
        assert!(!is_supported_image_magic(b"plain text file"));
    }

    #[test]
    fn image_extension_check_is_case_insensitive_for_the_four_formats() {
        for name in ["a.png", "A.PNG", "b.jpg", "b.JPEG", "c.gif", "d.WeBp"] {
            assert!(is_supported_image_extension(Path::new(name)), "{name}");
        }
        for name in ["doc.pdf", "notes.txt", "vector.svg", "photo.bmp", "noext"] {
            assert!(!is_supported_image_extension(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn formats_paths_and_refusal_messages_cleanly() {
        assert_eq!(
            format_file_path_for_draft(Path::new("/tmp/src/lib.rs")),
            "/tmp/src/lib.rs"
        );
        assert_eq!(
            format_file_path_for_draft(Path::new("/tmp/my folder/notes.md")),
            "\"/tmp/my folder/notes.md\""
        );
        assert_eq!(
            format_file_path_for_draft(Path::new(r"C:\Users\me\src\lib.rs")),
            r"C:\Users\me\src\lib.rs"
        );
        assert_eq!(
            format_file_path_for_draft(Path::new(r"C:\Users\me\My Docs\notes.md")),
            r#""C:\Users\me\My Docs\notes.md""#
        );
        assert_eq!(
            too_many_attachments_message(),
            "A prompt may carry at most 10 attachments"
        );
        assert_eq!(
            image_too_large_message(Some(MAX_ATTACHMENT_BYTES + 1)),
            "An image may be at most 5 MiB, and this one is 5.1 MiB"
        );
        assert_eq!(
            remote_file_path_refusal("studio"),
            "Local file paths can't be added to a prompt on studio"
        );
        assert_eq!(normalize_pasted_text("a\r\nb\rc\n"), "a\nb\nc\n");
    }
}
