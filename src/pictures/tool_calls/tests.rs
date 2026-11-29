//! A Tool Call's picture parts read under the limits on one Tool Call, and
//! kept.

use base64::engine::general_purpose::STANDARD;

use super::*;
use crate::attachments::AttachmentStore;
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
            Part::File(_) => Err(PictureNotKept::Unreadable),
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

/// Where a Server keeps pictures in `attachments`, reading files in the time
/// a Server gives them.
fn keeper(attachments: &AttachmentStore) -> PictureKeeper {
    PictureKeeper::new(attachments.clone(), crate::pictures::PICTURE_FILE_READING)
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

    pictures.keep(&keeper(&attachments)).await;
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
    pictures.keep(&keeper(&attachments)).await;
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

#[test]
fn a_part_cut_away_as_too_many_to_arrive_is_too_large_and_counts() {
    let mut pictures = ToolCallPictures::new();
    pictures.push_too_large();
    for _ in 0..15 {
        pictures.push_image(&encoded(&png()));
    }
    pictures.push_too_large();
    let read = read(&pictures);
    assert_eq!(read[0], Err(PictureNotKept::TooLarge));
    assert_eq!(read.len(), 17, "it has an entry");
    assert_eq!(
        read[16],
        Err(PictureNotKept::TooMany),
        "and counts among the sixteen"
    );
}

/// A part named by a file is read as it is kept, by the rule for a file a
/// Message names: where it stands, told by its first bytes, and counting
/// among the sixteen and the twenty mebibytes like any other part.
#[tokio::test]
async fn a_part_named_by_a_file_is_read_as_it_is_kept_by_the_rule_for_a_messages_file() {
    let (directory, attachments) = attachments().await;
    let shown = png_of(150, 7);
    let picture = directory.path().join("shown.png");
    std::fs::write(&picture, &shown).unwrap();
    let tiff = directory.path().join("scan.tiff");
    std::fs::write(&tiff, b"II*\0 a TIFF").unwrap();
    let mut pictures = ToolCallPictures::new();
    pictures.push_file(picture.to_str().unwrap());
    pictures.push_file(tiff.to_str().unwrap());
    pictures.push_file(directory.path().join("missing.png").to_str().unwrap());
    pictures.push_file(directory.path().to_str().unwrap());
    pictures.push_file("relative/shown.png");
    pictures.push_image(&encoded(&shown));
    assert_eq!(pictures.len(), 6);
    assert_eq!(
        said(&pictures.outcomes()),
        [Err(PictureNotKept::Unreadable); 6],
        "no file is read before it is kept"
    );

    pictures.keep(&keeper(&attachments)).await;
    let outcomes = pictures.outcomes();
    assert_eq!(
        said(&outcomes),
        [
            Ok(150),
            Err(PictureNotKept::NotAnImage),
            Err(PictureNotKept::NoFile),
            Err(PictureNotKept::NoFile),
            // Only its Provider knew what it was relative to.
            Err(PictureNotKept::Unreadable),
            Ok(150),
        ]
    );
    let id = outcomes[0].kept_picture().unwrap().id.clone();
    assert_eq!(
        outcomes[5].kept_picture().unwrap().id,
        id,
        "the same bytes once"
    );
    assert_eq!(
        attachments.fetch(id).await.unwrap().map(|(_, bytes)| bytes),
        Some(shown)
    );
}

#[tokio::test]
async fn a_file_past_a_pictures_size_is_too_large_and_one_past_what_is_left_too() {
    let (directory, attachments) = attachments().await;
    let mut pictures = ToolCallPictures::new();
    let big = png_of(MAX_PICTURE_BYTES, 8);
    pictures.push_image(&encoded(&big));
    pictures.push_image(&encoded(&png_of(MAX_PICTURE_BYTES - 1, 9)));
    let past = directory.path().join("past.png");
    std::fs::write(&past, png_of(MAX_PICTURE_BYTES + 1, 10)).unwrap();
    let left_out = directory.path().join("left-out.png");
    std::fs::write(&left_out, png_of(100, 11)).unwrap();
    let again = directory.path().join("again.png");
    std::fs::write(&again, &big).unwrap();
    pictures.push_file(past.to_str().unwrap());
    pictures.push_file(left_out.to_str().unwrap());
    pictures.push_file(again.to_str().unwrap());
    pictures.keep(&keeper(&attachments)).await;
    assert_eq!(
        said(&pictures.outcomes()),
        [
            Ok(MAX_PICTURE_BYTES as u64),
            Ok(MAX_PICTURE_BYTES as u64 - 1),
            Err(PictureNotKept::TooLarge),
            Err(PictureNotKept::TooLarge),
            Ok(MAX_PICTURE_BYTES as u64),
        ],
        "a file is taken from what is left after the parts that came with their bytes"
    );
}

#[tokio::test]
async fn a_file_not_read_in_the_time_a_tool_calls_files_are_given_could_not_be_read() {
    let (directory, attachments) = attachments().await;
    let picture = directory.path().join("shown.png");
    std::fs::write(&picture, png_of(130, 12)).unwrap();
    let mut pictures = ToolCallPictures::new();
    pictures.push_file(picture.to_str().unwrap());
    pictures.push_image(&encoded(&png_of(140, 13)));
    pictures
        .keep(&PictureKeeper::new(
            attachments.clone(),
            std::time::Duration::ZERO,
        ))
        .await;
    assert_eq!(
        said(&pictures.outcomes()),
        [Err(PictureNotKept::Unreadable), Ok(140)]
    );
}

/// Tool Calls read their files a few at a time, each waiting its turn within
/// its own time, so however many settle at once, reads that are slow and
/// finish are all kept, and no read is refused or said to be left running:
/// only a read left running past its time fills the room reads have.
#[tokio::test]
async fn nine_tool_calls_reading_slow_files_at_once_keep_them_all_and_tell_the_log_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let log_path = directory.path().join("reading.log");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(Arc::new(
            std::fs::File::create(&log_path).expect("create the Log"),
        ))
        .finish();
    let log = tracing::subscriber::set_default(subscriber);
    let reads = PictureFileReads::new(crate::pictures::PICTURE_FILE_READING);
    let slow = |paths: &[PathBuf]| {
        std::thread::sleep(std::time::Duration::from_millis(40));
        files::read_first(paths)
    };
    let mut calls = (0..9_u8)
        .map(|call| {
            let path = directory.path().join(format!("{call}.png"));
            std::fs::write(&path, png_of(100 + usize::from(call), call)).unwrap();
            let mut pictures = ToolCallPictures::new();
            pictures.push_file(path.to_str().unwrap());
            pictures
        })
        .collect::<Vec<_>>();
    // More Tool Calls than reads may run at once.
    const { assert!(9 > crate::pictures::MAX_PICTURE_READS_AT_ONCE) };
    futures_util::future::join_all(
        calls
            .iter_mut()
            .map(|pictures| pictures.read_files(&reads, slow)),
    )
    .await;
    for (call, pictures) in calls.iter().enumerate() {
        assert_eq!(read(pictures), [Ok(100 + call as u64)], "Tool Call {call}");
    }
    drop(log);
    let told = std::fs::read_to_string(&log_path).expect("read the Log");
    assert_eq!(told, "", "nothing was stuck, so nothing is told");
}
