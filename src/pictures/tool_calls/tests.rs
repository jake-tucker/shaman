//! A Tool Call's picture parts read under the limits on one Tool Call, and
//! kept.

use base64::engine::general_purpose::STANDARD;

use super::*;
use crate::pictures::tests::{png, png_of};

fn encoded(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

/// What each part came to before anything is stored: its length where it
/// was read, or why not.
fn read(pictures: &ToolCallPictures) -> Vec<Result<u64, PictureNotKept>> {
    pictures
        .parts
        .iter()
        .map(|part| match part {
            Part::Read { descriptor, .. } | Part::Again(descriptor) | Part::Stored(descriptor) => {
                Ok(descriptor.byte_length)
            }
            Part::NotKept(reason) => Err(*reason),
        })
        .collect()
}

fn said(outcomes: &[PictureOutcome]) -> Vec<Result<u64, PictureNotKept>> {
    outcomes
        .iter()
        .map(|outcome| match outcome.kept_picture() {
            Some(kept) => Ok(kept.byte_length),
            None => Err(outcome.reason_not_kept().expect("a reason")),
        })
        .collect()
}

async fn attachments() -> (tempfile::TempDir, AttachmentStore) {
    let directory = tempfile::tempdir().unwrap();
    let repository = crate::storage::StorageRepository::open(directory.path())
        .await
        .expect("open storage");
    (directory, AttachmentStore::new(repository))
}

#[test]
fn an_image_block_is_told_by_its_first_bytes_and_one_that_is_no_image_says_so() {
    let mut pictures = ToolCallPictures::new();
    pictures.push_image(&encoded(&png()));
    pictures.push_image(&encoded(b"II*\0 a TIFF, whatever it was called"));
    pictures.push_image("not base64 at all!");
    pictures.push_image(encoded(&png()).trim_end_matches('='));
    assert_eq!(
        read(&pictures),
        [
            Ok(png().len() as u64),
            Err(PictureNotKept::NotAnImage),
            Err(PictureNotKept::Unreadable),
            Ok(png().len() as u64),
        ],
        "padding or none, the same bytes are the same Picture"
    );
    let Part::Read { descriptor, .. } = &pictures.parts[0] else {
        unreachable!()
    };
    assert_eq!(descriptor.mime_type, "image/png");
    assert_eq!(
        descriptor.kind,
        crate::protocol::AttachmentKind::Image {
            width: 3,
            height: 2
        }
    );
    assert!(matches!(pictures.parts[3], Part::Again(_)));
}

#[test]
fn an_embedded_resource_is_a_picture_part_only_where_its_blob_begins_as_one() {
    let mut pictures = ToolCallPictures::new();
    pictures.push_blob(&encoded(b"%PDF-1.4 a document"));
    pictures.push_blob(&encoded(b"plain words"));
    pictures.push_blob("é is no base64 at all, however long it runs on for");
    pictures.push_blob(&encoded(&png_of(40, 7)));
    let mut truncated = png();
    truncated.truncate(14);
    pictures.push_blob(&encoded(&truncated));
    assert_eq!(
        read(&pictures),
        [Ok(40), Err(PictureNotKept::NotAnImage)],
        "a blob that begins as a picture is one even where its header is cut short"
    );
}

#[test]
fn the_first_sixteen_parts_are_read_and_every_one_past_them_is_too_many() {
    let mut pictures = ToolCallPictures::new();
    for tag in 0..18 {
        pictures.push_image(&encoded(&png_of(100, tag)));
    }
    pictures.push_blob(&encoded(&png_of(100, 99)));
    pictures.push_blob(&encoded(b"%PDF-1.4"));
    let read = read(&pictures);
    assert_eq!(read.len(), 19, "every picture part has an entry");
    assert!(read[..16].iter().all(Result::is_ok));
    assert_eq!(read[16..], [Err(PictureNotKept::TooMany); 3]);
}

#[test]
fn a_part_past_a_pictures_size_is_too_large_and_never_decoded() {
    let mut pictures = ToolCallPictures::new();
    pictures.push_image(&encoded(&png_of(MAX_PICTURE_BYTES, 1)));
    pictures.push_image(&encoded(&png_of(MAX_PICTURE_BYTES + 1, 2)));
    // Decoded, this would be no base64 and could not be read; it is too
    // large by its length alone.
    pictures.push_image(&"!".repeat(MAX_PICTURE_BYTES / 3 * 4 + 8));
    assert_eq!(
        read(&pictures),
        [
            Ok(MAX_PICTURE_BYTES as u64),
            Err(PictureNotKept::TooLarge),
            Err(PictureNotKept::TooLarge),
        ]
    );
}

#[test]
fn twenty_mebibytes_are_kept_together_the_same_bytes_counted_once() {
    let first = png_of(MAX_PICTURE_BYTES, 1);
    let mut pictures = ToolCallPictures::new();
    pictures.push_image(&encoded(&first));
    pictures.push_image(&encoded(&png_of(MAX_PICTURE_BYTES, 2)));
    pictures.push_image(&encoded(&png_of(100, 3)));
    pictures.push_image(&encoded(&first));
    assert_eq!(
        super::allowance::MAX_PICTURE_BYTES_TOGETHER,
        2 * MAX_PICTURE_BYTES
    );
    assert_eq!(
        read(&pictures),
        [
            Ok(MAX_PICTURE_BYTES as u64),
            Ok(MAX_PICTURE_BYTES as u64),
            Err(PictureNotKept::TooLarge),
            Ok(MAX_PICTURE_BYTES as u64),
        ]
    );
}

#[tokio::test]
async fn only_what_is_stored_is_kept_and_a_client_fetches_it_by_id() {
    let (_directory, attachments) = attachments().await;
    let shown = png_of(120, 4);
    let mut pictures = ToolCallPictures::new();
    pictures.push_image(&encoded(&shown));
    pictures.push_image(&encoded(b"GIF8 cut short"));
    pictures.push_image(&encoded(&shown));
    assert_eq!(
        said(&pictures.outcomes()),
        [
            Err(PictureNotKept::Unreadable),
            Err(PictureNotKept::NotAnImage),
            Err(PictureNotKept::Unreadable),
        ],
        "nothing stored is kept, so no id is handed over before its bytes can be fetched"
    );

    pictures.keep(&attachments).await;
    let outcomes = pictures.outcomes();
    assert_eq!(
        said(&outcomes),
        [Ok(120), Err(PictureNotKept::NotAnImage), Ok(120)]
    );
    let id = outcomes[0].kept_picture().unwrap().id.clone();
    assert_eq!(outcomes[2].kept_picture().unwrap().id, id);
    assert_eq!(
        attachments.fetch(id).await.unwrap().map(|(_, bytes)| bytes),
        Some(shown)
    );
}

#[tokio::test]
async fn bytes_that_cannot_be_stored_could_not_be_read_wherever_they_stand() {
    let (_directory, attachments) = attachments().await;
    let unstorable = png_of(200, 5);
    let mut descriptor = describe_picture(&unstorable).unwrap();
    // A kind no Server stores, standing in for any failure to store.
    descriptor.kind = crate::protocol::AttachmentKind::Unknown;
    let mut pictures = ToolCallPictures::new();
    pictures.push_image(&encoded(&png_of(100, 6)));
    pictures.parts.push(Part::Read {
        descriptor: descriptor.clone(),
        bytes: Arc::new(unstorable),
    });
    pictures.parts.push(Part::Again(descriptor));
    pictures.keep(&attachments).await;
    assert_eq!(
        said(&pictures.outcomes()),
        [
            Ok(100),
            Err(PictureNotKept::Unreadable),
            Err(PictureNotKept::Unreadable),
        ]
    );
}

#[test]
fn an_image_part_whose_bytes_were_not_handed_over_could_not_be_read_and_counts() {
    let mut pictures = ToolCallPictures::new();
    pictures.push_without_bytes();
    pictures.push_image(&encoded(&png()));
    for _ in 0..15 {
        pictures.push_without_bytes();
    }
    assert_eq!(
        read(&pictures)[..2],
        [Err(PictureNotKept::Unreadable), Ok(png().len() as u64)]
    );
    assert_eq!(read(&pictures).len(), 17, "it has an entry");
    assert_eq!(
        read(&pictures)[16],
        Err(PictureNotKept::TooMany),
        "and counts among the sixteen"
    );
}
