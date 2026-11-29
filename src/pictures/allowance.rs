//! What one Message or one Tool Call may keep of Pictures, spent the same way
//! by both (ADR-0086, ADR-0088): the first [`MAX_PICTURES`] pictures it
//! counts, and [`MAX_PICTURE_BYTES_TOGETHER`] of Pictures together, the same
//! bytes counted once; and how what is kept is stored. Which pictures count
//! is each reading's own: every image a Message names and each link or code
//! span it kept, and every picture part a Tool Call's result returned.

use std::collections::HashSet;

use crate::{
    attachments::AttachmentStore,
    protocol::{AttachmentDescriptor, AttachmentId, PictureNotKept},
};

/// The most pictures one Message or one Tool Call counts.
pub(crate) const MAX_PICTURES: usize = 16;

/// The most bytes one Message's or one Tool Call's Pictures keep together:
/// two of the largest.
pub(crate) const MAX_PICTURE_BYTES_TOGETHER: usize = 20 * 1024 * 1024;

/// What one Message or one Tool Call has spent of what it may keep.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Allowance {
    counted: usize,
    bytes: usize,
    kept: HashSet<AttachmentId>,
}

/// What taking a Picture from an [`Allowance`] came to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Taken {
    /// Bytes none before held, taken from what is left.
    New,
    /// The same bytes as a Picture taken before, which cost nothing more.
    Again,
}

impl Allowance {
    /// Whether as many pictures are counted as may be, so any other is one
    /// too many.
    pub(crate) fn is_full(&self) -> bool {
        self.counted >= MAX_PICTURES
    }

    /// Counts one more picture among the [`MAX_PICTURES`].
    pub(crate) fn count(&mut self) {
        self.counted += 1;
    }

    /// Takes the Picture `descriptor` describes from what is left: too large
    /// where its bytes, new, are past it.
    pub(crate) fn take(
        &mut self,
        descriptor: &AttachmentDescriptor,
    ) -> Result<Taken, PictureNotKept> {
        if self.kept.contains(&descriptor.id) {
            return Ok(Taken::Again);
        }
        let length = usize::try_from(descriptor.byte_length).unwrap_or(usize::MAX);
        if self.bytes.saturating_add(length) > MAX_PICTURE_BYTES_TOGETHER {
            return Err(PictureNotKept::TooLarge);
        }
        self.bytes += length;
        self.kept.insert(descriptor.id.clone());
        Ok(Taken::New)
    }
}

/// Stores each of `pictures`, distinct bytes each, where an Attachment's
/// bytes are kept, stamped so nothing reclaims one before the Session holding
/// it joins it, and answers the ids of those that could not be stored, which
/// could not be read wherever they stand. `whose` names what returned them,
/// for the Log.
pub(crate) async fn store(
    attachments: &AttachmentStore,
    pictures: impl IntoIterator<Item = (AttachmentDescriptor, Vec<u8>)>,
    whose: &str,
) -> HashSet<AttachmentId> {
    let mut unstored = HashSet::new();
    for (descriptor, bytes) in pictures {
        let id = descriptor.id.clone();
        if let Err(error) = attachments.keep_picture(descriptor, bytes).await {
            tracing::warn!(picture_id = %id, "{whose} Picture could not be stored: {error}");
            unstored.insert(id);
        }
    }
    unstored
}
