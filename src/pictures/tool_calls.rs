//! A Tool Call's Pictures (ADR-0088): the images its result returned, kept
//! as the Tool Call settles and before its completion is published, in the
//! store a Message's Pictures are kept in and under the same entry.
//!
//! An adapter hands over each picture part of a result as its Provider sent
//! it, in the result's order, through a [`ToolCallPictures`]; that is the
//! whole of what a Provider owes. The rest is the same for every Provider:
//!
//! - What is a picture part. An image block always is, whatever it holds. An
//!   embedded resource is one only where its blob begins as a PNG, JPEG, GIF
//!   or WebP image; a resource link hands over no bytes and is never one.
//! - The bytes are told an image by their first bytes, never by the type
//!   claimed for them, and measured from their header alone.
//! - The first [`MAX_TOOL_CALL_PICTURES`] parts of one Tool Call are read,
//!   and every part past them is too many, unread. A part is never decoded
//!   past what one Picture may be: its length is known from its encoding
//!   before a byte is decoded, and one past [`MAX_PICTURE_BYTES`] is too
//!   large as it stands. [`MAX_TOOL_CALL_PICTURE_BYTES`] are kept together,
//!   the same bytes counted once; a part past what is left is too large, and
//!   a later one that fits is still kept.
//! - Bytes that cannot be decoded could not be read.
//!
//! Orchestration then [keeps](ToolCallPictures::keep) them, storing each
//! distinct Picture once, before it publishes the completion carrying their
//! [outcomes](ToolCallPictures::outcomes). A Picture that was never stored,
//! or could not be, says it could not be read, so an id is never handed to a
//! Client before its bytes can be fetched.

use std::{collections::HashMap, fmt, sync::Arc};

use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};

use crate::{
    attachments::{AttachmentStore, PICTURE_HEAD_BYTES, begins_as_picture, describe_picture},
    protocol::{
        AttachmentDescriptor, AttachmentId, MAX_PICTURE_BYTES, PictureNotKept, PictureOutcome,
    },
};

/// The most picture parts of one Tool Call that are read.
pub(crate) const MAX_TOOL_CALL_PICTURES: usize = 16;

/// The most bytes one Tool Call's Pictures keep together: two of the
/// largest.
pub(crate) const MAX_TOOL_CALL_PICTURE_BYTES: usize = 20 * 1024 * 1024;

/// Base64 as Providers write it: the standard alphabet, padded or not.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// The pictures one Tool Call's result returned, in the result's order,
/// each read under the limits on one Tool Call and then kept, or not, with
/// why.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct ToolCallPictures {
    parts: Vec<Part>,
    /// The bytes of the distinct Pictures read so far, together.
    kept_bytes: usize,
}

/// One picture part, as far as it has come.
#[derive(Clone, Eq, PartialEq)]
enum Part {
    /// Read and measured, the first part holding these bytes, and not yet
    /// stored.
    Read {
        descriptor: AttachmentDescriptor,
        bytes: Arc<Vec<u8>>,
    },
    /// The same bytes as a part before it, stored with that one.
    Again(AttachmentDescriptor),
    /// Stored, and fetched by its id.
    Stored(AttachmentDescriptor),
    NotKept(PictureNotKept),
}

impl ToolCallPictures {
    /// None yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// An image block's bytes, as its Provider encoded them in base64: a
    /// picture part whatever they turn out to hold.
    pub fn push_image(&mut self, encoded: &str) {
        let part = self.read(encoded);
        self.parts.push(part);
    }

    /// An embedded resource's blob, as its Provider encoded it in base64: a
    /// picture part only where its first bytes begin as a picture, and
    /// otherwise passed over as no picture at all.
    pub fn push_blob(&mut self, encoded: &str) {
        if begins_as_a_picture(encoded) {
            self.push_image(encoded);
        }
    }

    /// How many picture parts were handed over.
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// What became of each picture part, in the result's order. A Picture
    /// read and not yet stored could not be read: only what [`Self::keep`]
    /// stored is kept.
    pub fn outcomes(&self) -> Vec<PictureOutcome> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Stored(descriptor) => PictureOutcome::kept(descriptor.clone()),
                Part::NotKept(reason) => PictureOutcome::not_kept(*reason),
                Part::Read { .. } | Part::Again(_) => {
                    PictureOutcome::not_kept(PictureNotKept::Unreadable)
                }
            })
            .collect()
    }

    /// Stores each distinct Picture read, once, where an Attachment's bytes
    /// are kept, stamped so nothing reclaims it before the Session the
    /// completion is published to joins it. A Picture whose bytes could not
    /// be stored could not be read, as could every part holding the same
    /// bytes.
    pub(crate) async fn keep(&mut self, attachments: &AttachmentStore) {
        let mut stored = HashMap::<AttachmentId, bool>::new();
        for part in &mut self.parts {
            let Part::Read { descriptor, bytes } = part else {
                continue;
            };
            let descriptor = descriptor.clone();
            let bytes =
                Arc::try_unwrap(std::mem::take(bytes)).unwrap_or_else(|shared| (*shared).clone());
            let id = descriptor.id.clone();
            let kept = match attachments.keep_picture(descriptor.clone(), bytes).await {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(picture_id = %id, "a Tool Call's Picture could not be stored: {error}");
                    false
                }
            };
            stored.insert(id, kept);
            *part = if kept {
                Part::Stored(descriptor)
            } else {
                Part::NotKept(PictureNotKept::Unreadable)
            };
        }
        for part in &mut self.parts {
            if let Part::Again(descriptor) = part {
                *part = if stored.get(&descriptor.id).copied().unwrap_or(false) {
                    Part::Stored(descriptor.clone())
                } else {
                    Part::NotKept(PictureNotKept::Unreadable)
                };
            }
        }
    }

    /// What the next picture part comes to, read under the limits on one
    /// Tool Call.
    fn read(&mut self, encoded: &str) -> Part {
        if self.parts.len() >= MAX_TOOL_CALL_PICTURES {
            return Part::NotKept(PictureNotKept::TooMany);
        }
        if decoded_length(encoded) > MAX_PICTURE_BYTES {
            return Part::NotKept(PictureNotKept::TooLarge);
        }
        let Ok(bytes) = BASE64.decode(encoded) else {
            return Part::NotKept(PictureNotKept::Unreadable);
        };
        if bytes.len() > MAX_PICTURE_BYTES {
            return Part::NotKept(PictureNotKept::TooLarge);
        }
        let Some(descriptor) = describe_picture(&bytes) else {
            return Part::NotKept(PictureNotKept::NotAnImage);
        };
        if self.holds(&descriptor.id) {
            return Part::Again(descriptor);
        }
        if self.kept_bytes + bytes.len() > MAX_TOOL_CALL_PICTURE_BYTES {
            return Part::NotKept(PictureNotKept::TooLarge);
        }
        self.kept_bytes += bytes.len();
        Part::Read {
            descriptor,
            bytes: Arc::new(bytes),
        }
    }

    /// Whether a part before holds the Picture `id` names.
    fn holds(&self, id: &AttachmentId) -> bool {
        self.parts.iter().any(|part| match part {
            Part::Read { descriptor, .. } | Part::Stored(descriptor) => descriptor.id == *id,
            Part::Again(_) | Part::NotKept(_) => false,
        })
    }
}

/// How many bytes `encoded` decodes to, where it is base64, known from its
/// length alone; past what it could decode to where it is not.
fn decoded_length(encoded: &str) -> usize {
    encoded.trim_end_matches('=').len().saturating_mul(3) / 4
}

/// Whether the base64 `encoded` begins as a picture, decoding no more of it
/// than tells.
fn begins_as_a_picture(encoded: &str) -> bool {
    // Four characters of base64 are three bytes, so a whole number of them
    // decodes to the head and no further.
    let head_characters = PICTURE_HEAD_BYTES.div_ceil(3) * 4;
    let head = if encoded.len() > head_characters {
        // No base64 holds a character that does not end where a byte does.
        let Some(head) = encoded.get(..head_characters) else {
            return false;
        };
        head
    } else {
        encoded
    };
    BASE64
        .decode(head)
        .is_ok_and(|head| begins_as_picture(&head))
}

#[cfg(test)]
impl ToolCallPictures {
    /// What each part came to as it was read, before anything is stored:
    /// the Picture it would keep, or why not.
    pub(crate) fn as_read(&self) -> Vec<Result<AttachmentDescriptor, PictureNotKept>> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Read { descriptor, .. }
                | Part::Again(descriptor)
                | Part::Stored(descriptor) => Ok(descriptor.clone()),
                Part::NotKept(reason) => Err(*reason),
            })
            .collect()
    }
}

impl fmt::Debug for ToolCallPictures {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_list().entries(&self.parts).finish()
    }
}

impl fmt::Debug for Part {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { descriptor, .. } => {
                formatter.debug_tuple("Read").field(descriptor).finish()
            }
            Self::Again(descriptor) => formatter.debug_tuple("Again").field(descriptor).finish(),
            Self::Stored(descriptor) => formatter.debug_tuple("Stored").field(descriptor).finish(),
            Self::NotKept(reason) => formatter.debug_tuple("NotKept").field(reason).finish(),
        }
    }
}

#[cfg(test)]
mod tests;
