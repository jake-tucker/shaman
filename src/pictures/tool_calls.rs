//! A Tool Call's Pictures (ADR-0088): the images its result returned, kept
//! as the Tool Call settles and before its completion is published, in the
//! store a Message's Pictures are kept in and under the same entry.
//!
//! An adapter hands over each picture part of a result as its Provider sent
//! it, in the result's order, through a [`ToolCallPictures`]; that is the
//! whole of what a Provider owes. The rest is the same for every Provider:
//!
//! - What is a picture part. An image block always is, whatever it holds,
//!   and so is one whose bytes were not handed over, standing by an address
//!   or a reference, which could not be read, or cut away as too many to
//!   arrive, which was too large. An embedded resource is one only where its
//!   blob begins as a PNG, JPEG, GIF or WebP image; a resource link hands
//!   over no bytes and is never one. A Tool that hands over no bytes and
//!   names the file it read them from, as Codex's `view_image` does, hands
//!   over a picture part named by that path, which the Server reads, once,
//!   as the part is kept, by the rule for a file a Message names: where it
//!   stands, and refused where it is spelt as on a host (ADR-0086).
//! - The bytes are told an image by their first bytes, never by the type
//!   claimed for them, and measured from their header alone.
//! - The [`Allowance`] a Message's pictures are read under: the first
//!   [`MAX_PICTURES`](super::allowance::MAX_PICTURES) parts of one Tool Call, every one
//!   counting, kept or not, as a Message's images do, and every part past
//!   them too many, unread; and
//!   [`MAX_PICTURE_BYTES_TOGETHER`](super::allowance::MAX_PICTURE_BYTES_TOGETHER) kept
//!   together, the same bytes counted once, a part past what is left too
//!   large and a later one that fits still kept. A part is never decoded past
//!   what one Picture may be: its length is known from its encoding before a
//!   byte is decoded, and one past [`MAX_PICTURE_BYTES`] is too large as it
//!   stands.
//! - Bytes that cannot be decoded could not be read.
//! - A file is read within the time one Tool Call's files are given, once
//!   its turn comes among the Tool Calls reading at once, and on the threads
//!   every picture's file is read on ([`PictureFileReads`]); one not read by
//!   then could not be read. It is taken from what is left as it is read, so
//!   after any part handed over with its bytes, which no Provider mixes with
//!   it in one result.
//!
//! Orchestration then [keeps](ToolCallPictures::keep) them, reading each
//! file and storing each distinct Picture once, before it publishes the
//! completion carrying their [outcomes](ToolCallPictures::outcomes). A
//! Picture that was never stored, or could not be, says it could not be
//! read, so an id is never handed to a Client before its bytes can be
//! fetched.

use std::{fmt, path::PathBuf, sync::Arc};

use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};

use super::allowance::{self, Allowance, Taken};
use super::{FileReading, PictureFileReads, PictureKeeper, files, places};
use crate::{
    attachments::{PICTURE_HEAD_BYTES, begins_as_picture, describe_picture},
    protocol::{AttachmentDescriptor, MAX_PICTURE_BYTES, PictureNotKept, PictureOutcome},
};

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
    /// What the parts read so far have spent of what one Tool Call may keep.
    allowance: Allowance,
}

/// One picture part, as far as it has come.
#[derive(Clone, Eq, PartialEq)]
enum Part {
    /// Named by the file it is to be read from, and not yet read.
    File(PathBuf),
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
        self.push_counted(|allowance| decoded(allowance, encoded));
    }

    /// An embedded resource's blob, as its Provider encoded it in base64: a
    /// picture part only where its first bytes begin as a picture, and
    /// otherwise passed over as no picture at all.
    pub fn push_blob(&mut self, encoded: &str) {
        if begins_as_a_picture(encoded) {
            self.push_image(encoded);
        }
    }

    /// An image part whose bytes were not handed over: one standing by an
    /// address, or by a reference to bytes sent elsewhere. A picture part all
    /// the same, which could not be read.
    pub fn push_without_bytes(&mut self) {
        self.push_counted(|_| Part::NotKept(PictureNotKept::Unreadable));
    }

    /// An image part whose bytes were cut away before they were handed over,
    /// as too many to arrive: a picture part, too large.
    pub fn push_too_large(&mut self) {
        self.push_counted(|_| Part::NotKept(PictureNotKept::TooLarge));
    }

    /// A picture part handed over as the path of the file its Tool read it
    /// from, which the Server reads as it is [kept](Self::keep), by the rule
    /// for a file a Message names. A path that rule refuses could not be
    /// read.
    pub fn push_file(&mut self, path: &str) {
        self.push_counted(|_| {
            places::reading_a_tools_path(path)
                .map_or(Part::NotKept(PictureNotKept::Unreadable), Part::File)
        });
    }

    /// The next picture part, counting among the parts one Tool Call reads:
    /// one too many where as many are counted as may be, and otherwise what
    /// `part` makes of it from what is left.
    fn push_counted(&mut self, part: impl FnOnce(&mut Allowance) -> Part) {
        let part = if self.allowance.is_full() {
            Part::NotKept(PictureNotKept::TooMany)
        } else {
            self.allowance.count();
            part(&mut self.allowance)
        };
        self.parts.push(part);
    }

    /// How many picture parts were handed over.
    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    /// What became of each picture part, in the result's order. A Picture
    /// read and not yet stored could not be read, nor could a file not yet
    /// read: only what [`Self::keep`] stored is kept.
    pub fn outcomes(&self) -> Vec<PictureOutcome> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Stored(descriptor) => PictureOutcome::kept(descriptor.clone()),
                Part::NotKept(reason) => PictureOutcome::not_kept(*reason),
                Part::File(_) | Part::Read { .. } | Part::Again(_) => {
                    PictureOutcome::not_kept(PictureNotKept::Unreadable)
                }
            })
            .collect()
    }

    /// Reads each file a part is named by, by `keeper`'s reads, then stores
    /// each distinct Picture read, once, where an Attachment's bytes are
    /// kept, stamped so nothing reclaims it before the Session the completion
    /// is published to joins it. A Picture whose bytes could not be stored
    /// could not be read, as could every part holding the same bytes.
    pub(crate) async fn keep(&mut self, keeper: &PictureKeeper) {
        self.read_files(&keeper.reads, files::read_first).await;
        let read = self
            .parts
            .iter_mut()
            .filter_map(|part| match part {
                Part::Read { descriptor, bytes } => Some((
                    descriptor.clone(),
                    Arc::try_unwrap(std::mem::take(bytes))
                        .unwrap_or_else(|shared| (*shared).clone()),
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        let unstored = allowance::store(&keeper.attachments, read, "a Tool Call's").await;
        for part in &mut self.parts {
            if let Part::Read { descriptor, .. } | Part::Again(descriptor) = part {
                *part = if unstored.contains(&descriptor.id) {
                    Part::NotKept(PictureNotKept::Unreadable)
                } else {
                    Part::Stored(descriptor.clone())
                };
            }
        }
    }

    /// Reads each file a part is named by, with `read`, in the result's
    /// order, once this Tool Call's turn among those reading at once comes,
    /// and until the time one Tool Call's files are given is out, the wait
    /// for its turn among it; a file not read by then could not be read.
    async fn read_files<R>(&mut self, reads: &PictureFileReads, read: R)
    where
        R: Fn(&[PathBuf]) -> Result<files::ReadPicture, PictureNotKept> + Clone + Send + 'static,
    {
        if !self.parts.iter().any(|part| matches!(part, Part::File(_))) {
            return;
        }
        let time_out = std::pin::pin!(reads.time_out());
        let mut reading = FileReading::new(time_out, &reads.threads);
        let _turn = reading.wait_for(reads.tool_calls.acquire()).await;
        let Self { parts, allowance } = self;
        for part in parts.iter_mut() {
            if let Part::File(path) = part {
                *part = match reading.read(vec![path.clone()], read.clone()).await {
                    Ok(picture) => taken(allowance, picture.descriptor, picture.bytes),
                    Err(reason) => Part::NotKept(reason),
                };
            }
        }
    }
}

/// What a picture part's base64 comes to, counted already, read under the
/// limits on one Tool Call from what is left of `allowance`.
fn decoded(allowance: &mut Allowance, encoded: &str) -> Part {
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
    taken(allowance, descriptor, bytes)
}

/// What a Picture read comes to, taken from what is left of `allowance`.
fn taken(allowance: &mut Allowance, descriptor: AttachmentDescriptor, bytes: Vec<u8>) -> Part {
    match allowance.take(&descriptor) {
        Ok(Taken::New) => Part::Read {
            descriptor,
            bytes: Arc::new(bytes),
        },
        Ok(Taken::Again) => Part::Again(descriptor),
        Err(reason) => Part::NotKept(reason),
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
    /// the Picture it would keep, or why not. A file not yet read could not
    /// be.
    pub(crate) fn as_read(&self) -> Vec<Result<AttachmentDescriptor, PictureNotKept>> {
        self.parts
            .iter()
            .map(|part| match part {
                Part::Read { descriptor, .. }
                | Part::Again(descriptor)
                | Part::Stored(descriptor) => Ok(descriptor.clone()),
                Part::File(_) => Err(PictureNotKept::Unreadable),
                Part::NotKept(reason) => Err(*reason),
            })
            .collect()
    }

    /// The file each part named by one is to be read from, in order.
    pub(crate) fn files(&self) -> Vec<&std::path::Path> {
        self.parts
            .iter()
            .filter_map(|part| match part {
                Part::File(path) => Some(path.as_path()),
                _ => None,
            })
            .collect()
    }

    /// Reads each file a part is named by as [`Self::keep`] would, for an
    /// adapter's tests, which run no Server and no runtime.
    pub(crate) fn read_files_here(&mut self) {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime to read on")
            .block_on(self.read_files(
                &PictureFileReads::new(super::PICTURE_FILE_READING),
                files::read_first,
            ));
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
            Self::File(path) => formatter.debug_tuple("File").field(path).finish(),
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
