//! What names a Client's asks about Attachments, so each answer reaches what
//! asked for it: a paste read from the host clipboard, a check of whether a
//! recalled Prompt's Attachments are still stored, and a thumbnail fetched to
//! draw one by. The runtime carries each ask out and hands its answer back
//! under the same name.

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
