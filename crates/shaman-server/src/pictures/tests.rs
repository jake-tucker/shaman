//! The reading of one Message's pictures as a whole: which names say
//! anything, in what order, under which limits, and what the probe's
//! captured Messages come to.

#[cfg(unix)]
use std::path::Component;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::*;
use crate::protocol::AttachmentDescriptor;
use tokio::sync::oneshot;

/// The smallest PNG whose header measures it: 3 by 2 pixels.
pub(crate) fn png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR".to_vec();
    bytes.extend_from_slice(&3_u32.to_be_bytes());
    bytes.extend_from_slice(&2_u32.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    bytes
}

/// A PNG of its own bytes, `length` long, so no two share an id.
pub(crate) fn png_of(length: usize, tag: u8) -> Vec<u8> {
    let mut bytes = png();
    bytes.resize(length.max(bytes.len()), tag);
    bytes
}

fn places_in(directory: &Path) -> Places {
    Places {
        home: Some(directory.join("home")),
        execution_directory: directory.join("work").join("app"),
        worktree_root: Some(directory.join("work")),
    }
}

/// A directory holding the files the tests name, laid out as `places_in`
/// reads them.
fn workspace() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("make a directory to read");
    for path in ["home", "work/app"] {
        std::fs::create_dir_all(directory.path().join(path)).unwrap();
    }
    directory
}

fn write(directory: &Path, path: &str, bytes: &[u8]) {
    let path = directory.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// What each entry says: its name, how it was named, and either the length
/// it kept or why it kept nothing.
fn said(entries: &[MessagePicture]) -> Vec<(String, PictureNaming, Result<u64, PictureNotKept>)> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.name().to_owned(),
                entry.named_as(),
                entry
                    .kept()
                    .map(|kept| kept.byte_length)
                    .ok_or(entry.reason_not_kept().unwrap_or(PictureNotKept::Unknown)),
            )
        })
        .collect()
}

async fn read_in(directory: &Path, content: &str) -> ReadMessage {
    read_message(
        content,
        &places_in(directory),
        time_out_after(PICTURE_FILE_READING),
        &ReadThreads::new(MAX_PICTURE_READS_AT_ONCE),
        files::read_first,
    )
    .await
}

#[tokio::test]
async fn an_image_a_link_and_a_whole_path_code_span_each_yield_a_picture() {
    let directory = workspace();
    let root = directory.path();
    write(root, "work/app/docs/shown.png", &png_of(100, 1));
    write(root, "work/app/docs/linked.png", &png_of(200, 2));
    write(root, "work/app/docs/spanned.png", &png_of(300, 3));
    let read = read_in(
        root,
        "![shown](docs/shown.png), [linked](docs/linked.png) and `docs/spanned.png`.",
    )
    .await;
    assert_eq!(
        said(&read.entries),
        [
            ("docs/shown.png".to_owned(), PictureNaming::Image, Ok(100)),
            ("docs/linked.png".to_owned(), PictureNaming::Link, Ok(200)),
            (
                "docs/spanned.png".to_owned(),
                PictureNaming::CodeSpan,
                Ok(300)
            ),
        ]
    );
    assert_eq!(read.kept.len(), 3);
}

#[tokio::test]
async fn an_image_not_kept_says_why_and_a_link_or_code_span_that_yields_nothing_says_nothing() {
    let directory = workspace();
    let root = directory.path();
    write(root, "work/app/docs/notes.png", b"plain words");
    let read = read_in(
        root,
        "![gone](docs/gone.png) ![notes](docs/notes.png) [gone](docs/gone-link.png) \
         [notes](docs/notes.png) `docs/gone-span.png` `open docs/notes.png` \
         ![web](https://example.com/a.png) ![no directory](a.png) ![other](~reader/a.png) \
         ![host](file://server/a.png) [other](~reader/b.png) [host](file://server/b.png)",
    )
    .await;
    let not_kept = |name: &str, reason| (name.to_owned(), PictureNaming::Image, Err(reason));
    assert_eq!(
        said(&read.entries),
        [
            not_kept("docs/gone.png", PictureNotKept::NoFile),
            not_kept("docs/notes.png", PictureNotKept::NotAnImage),
            not_kept("~reader/a.png", PictureNotKept::Unreadable),
            not_kept("file://server/a.png", PictureNotKept::Unreadable),
        ],
        "an image refused could not be read, and one naming no file has no entry"
    );
    assert!(read.kept.is_empty());
}

#[tokio::test]
async fn a_relative_name_is_read_from_the_execution_directory_before_the_worktree_root() {
    let directory = workspace();
    let root = directory.path();
    write(root, "work/app/docs/both.png", &png_of(100, 1));
    write(root, "work/docs/both.png", &png_of(200, 2));
    write(root, "work/docs/root-only.png", &png_of(300, 3));
    write(root, "home/Pictures/team photo.png", &png_of(400, 4));
    let read = read_in(
        root,
        "![both](docs/both.png) ![root](docs/root-only.png) ![home](~/Pictures/team%20photo.png)",
    )
    .await;
    assert_eq!(
        said(&read.entries),
        [
            ("docs/both.png".to_owned(), PictureNaming::Image, Ok(100)),
            (
                "docs/root-only.png".to_owned(),
                PictureNaming::Image,
                Ok(300)
            ),
            (
                "~/Pictures/team%20photo.png".to_owned(),
                PictureNaming::Image,
                Ok(400)
            ),
        ]
    );
}

#[tokio::test]
async fn sixteen_names_are_read_images_first_and_a_link_counts_only_where_kept() {
    let directory = workspace();
    let root = directory.path();
    let mut content = String::new();
    // Links come first in the Message, two of them naming nothing.
    for index in 0..12 {
        write(
            root,
            &format!("work/app/links/{index}.png"),
            &png_of(100 + index, 10),
        );
        content.push_str(&format!("[link {index}](links/{index}.png) "));
    }
    content.push_str("[nothing](links/missing.png) `links/missing-too.png` ");
    // Then six images, one naming nothing, so the images take six of the
    // sixteen whatever they yield.
    for index in 0..5 {
        write(
            root,
            &format!("work/app/images/{index}.png"),
            &png_of(200 + index, 20),
        );
        content.push_str(&format!("![image {index}](images/{index}.png) "));
    }
    content.push_str("![missing](images/missing.png)");

    let read = read_in(root, &content).await;
    let said = said(&read.entries);
    assert_eq!(said.len(), 16, "{said:?}");
    assert!(
        said[..6]
            .iter()
            .all(|(_, named_as, _)| *named_as == PictureNaming::Image),
        "the images are taken first: {said:?}"
    );
    assert_eq!(
        said[5],
        (
            "images/missing.png".to_owned(),
            PictureNaming::Image,
            Err(PictureNotKept::NoFile)
        )
    );
    assert_eq!(
        said[6..]
            .iter()
            .map(|(name, _, _)| name.as_str())
            .collect::<Vec<_>>(),
        (0..10)
            .map(|index| format!("links/{index}.png"))
            .collect::<Vec<_>>(),
        "ten links fill the sixteen, in the order written, the two naming nothing not counting"
    );
}

#[tokio::test]
async fn an_image_past_sixteen_is_too_many() {
    let directory = workspace();
    let root = directory.path();
    let mut content = String::new();
    for index in 0..17 {
        write(
            root,
            &format!("work/app/images/{index}.png"),
            &png_of(100 + index, 1),
        );
        content.push_str(&format!("![{index}](images/{index}.png) "));
    }
    content.push_str("[link](images/0.png) `images/1.png` [late](images/2.png)");
    let read = read_in(root, &content).await;
    let said = said(&read.entries);
    assert_eq!(
        said.len(),
        17,
        "a name written again has no entry of its own"
    );
    assert!(said[..16].iter().all(|(_, _, outcome)| outcome.is_ok()));
    assert_eq!(said[16].2, Err(PictureNotKept::TooMany));
    assert_eq!(read.kept.len(), 16);
}

#[tokio::test]
async fn twenty_mebibytes_are_kept_together_the_same_bytes_counted_and_stored_once() {
    let directory = workspace();
    let root = directory.path();
    let large = crate::protocol::MAX_PICTURE_BYTES;
    write(root, "work/app/a.png", &png_of(large, 1));
    write(root, "work/app/copy/a.png", &png_of(large, 1));
    write(root, "work/app/b.png", &png_of(large - 1024 * 1024, 2));
    write(root, "work/app/c.png", &png_of(large, 3));
    write(root, "work/app/small.png", &png_of(1000, 4));
    let read = read_in(
        root,
        "![a](./a.png) ![again](copy/a.png) ![b](./b.png) ![c](./c.png) ![small](./small.png)",
    )
    .await;
    let said = said(&read.entries);
    assert_eq!(
        said.iter()
            .map(|(_, _, outcome)| *outcome)
            .collect::<Vec<_>>(),
        [
            Ok(large as u64),
            Ok(large as u64),
            Ok((large - 1024 * 1024) as u64),
            Err(PictureNotKept::TooLarge),
            Ok(1000),
        ],
        "the copy of a's bytes costs nothing, c is past the mebibyte left, and small still fits"
    );
    assert_eq!(read.entries[0].kept(), read.entries[1].kept());
    assert_eq!(
        read.kept.len(),
        3,
        "the same bytes named twice are held once"
    );
    assert!(
        read.kept.iter().map(|kept| kept.bytes.len()).sum::<usize>()
            <= allowance::MAX_PICTURE_BYTES_TOGETHER
    );
}

#[tokio::test]
async fn two_of_the_largest_pictures_fill_what_one_message_keeps() {
    let directory = workspace();
    let root = directory.path();
    let large = crate::protocol::MAX_PICTURE_BYTES;
    write(root, "work/app/a.png", &png_of(large, 1));
    write(root, "work/app/b.png", &png_of(large, 2));
    write(root, "work/app/small.png", &png());
    let read = read_in(root, "![a](./a.png) ![b](./b.png) ![small](./small.png)").await;
    assert_eq!(
        said(&read.entries)
            .into_iter()
            .map(|(_, _, outcome)| outcome)
            .collect::<Vec<_>>(),
        [
            Ok(large as u64),
            Ok(large as u64),
            Err(PictureNotKept::TooLarge),
        ],
        "exactly twenty mebibytes are kept, and a byte past them is not"
    );
}

/// A read that holds until the test lets it go, saying as it begins that
/// its Message's time is out, so what comes before it and after it is told
/// apart without a race against a clock.
#[derive(Clone)]
struct HeldRead {
    held: PathBuf,
    asked: Arc<Mutex<Vec<PathBuf>>>,
    time_out: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    gate: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl HeldRead {
    fn new(held: PathBuf) -> (Self, oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (time_out, timed_out) = oneshot::channel();
        let (open, gate) = std::sync::mpsc::channel();
        (
            Self {
                held,
                asked: Arc::default(),
                time_out: Arc::new(Mutex::new(Some(time_out))),
                gate: Arc::new(Mutex::new(gate)),
            },
            timed_out,
            open,
        )
    }

    fn read(&self, candidates: &[PathBuf]) -> Result<files::ReadPicture, PictureNotKept> {
        self.asked.lock().unwrap().push(candidates[0].clone());
        if candidates[0] == self.held {
            if let Some(time_out) = self.time_out.lock().unwrap().take() {
                let _ = time_out.send(());
            }
            let _ = self.gate.lock().unwrap().recv();
        }
        Ok(files::ReadPicture {
            descriptor: crate::attachments::describe_picture(&png()).unwrap(),
            bytes: png(),
        })
    }
}

fn reader(
    held: &HeldRead,
) -> impl Fn(&[PathBuf]) -> Result<files::ReadPicture, PictureNotKept> + Clone + Send + 'static {
    let held = held.clone();
    move |candidates: &[PathBuf]| held.read(candidates)
}

#[tokio::test]
async fn a_messages_files_are_given_their_time_together_and_an_image_unread_by_then_could_not_be_read()
 {
    let directory = workspace();
    let places = places_in(directory.path());
    let (held, timed_out, open) = HeldRead::new(places.execution_directory.join("slow/a.png"));
    let read = read_message(
        "![fast](fast/a.png) ![slow](slow/a.png) ![after](after/a.png) [link](link/a.png)",
        &places,
        async {
            let _ = timed_out.await;
        },
        &ReadThreads::new(MAX_PICTURE_READS_AT_ONCE),
        reader(&held),
    )
    .await;
    open.send(()).unwrap();
    assert_eq!(
        said(&read.entries)
            .into_iter()
            .map(|(name, _, outcome)| (name, outcome.map(drop)))
            .collect::<Vec<_>>(),
        [
            ("fast/a.png".to_owned(), Ok(())),
            ("slow/a.png".to_owned(), Err(PictureNotKept::Unreadable)),
            ("after/a.png".to_owned(), Err(PictureNotKept::Unreadable)),
        ]
    );
    assert_eq!(
        held.asked.lock().unwrap().len(),
        2,
        "nothing is read once the time is out"
    );
}

/// A read left running past its Message's time holds its thread and its
/// room, so while as many reads run as may, stuck or not, no Message begins
/// another and its image could not be read; once one finishes, reading goes
/// on. The Log is told as a read is left running, and once as the reads
/// fill, however many images they refuse.
#[tokio::test]
async fn no_read_begins_while_as_many_reads_run_as_may_and_the_log_is_told_once() {
    let directory = workspace();
    let places = places_in(directory.path());
    let reads = ReadThreads::new(1);
    let (held, timed_out, open) = HeldRead::new(places.execution_directory.join("stuck/a.png"));
    let log_path = directory.path().join("reading.log");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_writer(Arc::new(
            std::fs::File::create(&log_path).expect("create the Log"),
        ))
        .finish();
    let log = tracing::subscriber::set_default(subscriber);
    let first = read_message(
        "![stuck](stuck/a.png)",
        &places,
        async {
            let _ = timed_out.await;
        },
        &reads,
        reader(&held),
    )
    .await;
    assert_eq!(
        first.entries[0].reason_not_kept(),
        Some(PictureNotKept::Unreadable)
    );
    assert_eq!(reads.running(), 1, "the stuck read holds its room");

    let second = read_message(
        "![next](next/a.png) ![again](again/a.png)",
        &places,
        std::future::pending(),
        &reads,
        reader(&held),
    )
    .await;
    assert_eq!(
        second
            .entries
            .iter()
            .map(MessagePicture::reason_not_kept)
            .collect::<Vec<_>>(),
        [Some(PictureNotKept::Unreadable); 2]
    );
    assert_eq!(
        held.asked.lock().unwrap().len(),
        1,
        "the second Message's files are never asked for"
    );
    drop(log);
    let told = std::fs::read_to_string(&log_path).expect("read the Log");
    assert_eq!(
        told.matches("is left running past the time its Message or")
            .count(),
        1,
        "{told}"
    );
    assert_eq!(
        told.matches("as many reads of a picture's file are running as may be")
            .count(),
        1,
        "told once as the reads fill, not for each image refused: {told}"
    );

    open.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while reads.running() > 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the read left running finishes once let go");
    let third = read_message(
        "![next](next/a.png)",
        &places,
        std::future::pending(),
        &reads,
        reader(&held),
    )
    .await;
    assert!(third.entries[0].kept().is_some());
    assert_eq!(
        reads.running(),
        0,
        "a read that finishes gives its room back"
    );
}

#[tokio::test]
async fn a_picture_that_cannot_be_stored_could_not_be_read_and_its_link_says_nothing() {
    let directory = workspace();
    let storage = directory.path().join("storage");
    std::fs::create_dir_all(&storage).unwrap();
    let repository = crate::storage::StorageRepository::open(&storage)
        .await
        .expect("open storage");
    let attachments = AttachmentStore::new(repository.clone());
    let descriptor = |bytes: &[u8]| -> AttachmentDescriptor {
        crate::attachments::describe_picture(bytes).unwrap()
    };
    let stored = png_of(100, 1);
    let mut unknown = descriptor(&png_of(200, 2));
    // A kind no Server stores, standing in for any failure to store.
    unknown.kind = crate::protocol::AttachmentKind::Unknown;
    let read = ReadMessage {
        entries: vec![
            MessagePicture::new(
                "a.png",
                PictureNaming::Image,
                PictureOutcome::kept(descriptor(&stored)),
            ),
            MessagePicture::new(
                "b.png",
                PictureNaming::Image,
                PictureOutcome::kept(unknown.clone()),
            ),
            MessagePicture::new(
                "b-link.png",
                PictureNaming::Link,
                PictureOutcome::kept(unknown.clone()),
            ),
        ],
        kept: vec![
            files::ReadPicture {
                descriptor: descriptor(&stored),
                bytes: stored.clone(),
            },
            files::ReadPicture {
                descriptor: unknown,
                bytes: png_of(200, 2),
            },
        ],
    };
    let entries = keep(&attachments, read).await;
    assert_eq!(
        said(&entries),
        [
            ("a.png".to_owned(), PictureNaming::Image, Ok(100)),
            (
                "b.png".to_owned(),
                PictureNaming::Image,
                Err(PictureNotKept::Unreadable)
            ),
        ]
    );
    assert_eq!(
        attachments
            .fetch(descriptor(&stored).id)
            .await
            .unwrap()
            .map(|(_, bytes)| bytes),
        Some(stored),
        "a kept Picture is read back by the Attachment's id"
    );
}

/// The fixture of every spelling, read against a Workspace holding the
/// files its links and two of its images name: the images are taken first
/// though written after the links, and the links fill what the images leave
/// of the sixteen, the rest saying nothing.
#[tokio::test]
async fn the_fixture_of_every_spelling_is_read_images_first_and_its_links_past_the_cap_say_nothing()
{
    let directory = workspace();
    let root = directory.path();
    for index in 1..=17_u8 {
        write(
            root,
            &format!("work/app/links/{index:02}.png"),
            &png_of(100 + usize::from(index), index),
        );
    }
    write(root, "work/app/docs/architecture.png", &png_of(500, 50));
    write(root, "work/app/docs/reference.png", &png_of(600, 60));
    let markdown = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/message_pictures/spellings.md"
    ))
    .expect("read the fixture of Markdown");
    // The fixture's absolute paths name the machine's own `/tmp/acme`, which
    // anything may have left a file in: they are read here from a directory
    // of the test's own that holds nothing, spelt with `/` and a leading one
    // on every platform, its spaces percent-encoded, as a `file:` URL's path.
    let absent = format!(
        "/{}",
        root.join("absent")
            .to_str()
            .expect("a temporary path is text")
            .replace('\\', "/")
            .trim_start_matches('/')
            .replace(' ', "%20")
    );
    let rooted = |text: &str| {
        text.replace("/private/tmp/acme", &absent)
            .replace("/tmp/acme", &absent)
    };
    let read = read_in(root, &rooted(&markdown)).await;
    let image = |name: &str, outcome| (rooted(name), PictureNaming::Image, outcome);
    let no_file = Err(PictureNotKept::NoFile);
    let mut expected = vec![
        image("design notes/login flow.png", no_file),
        image("design%20notes/monthly%20revenue.png", no_file),
        image("file:///tmp/acme/deps.png", no_file),
        image("file://localhost/tmp/acme/local.png", no_file),
        image("/private/tmp/acme/shot.png", no_file),
        image("docs/architecture.png", Ok(500)),
        image("docs/reference.png", Ok(600)),
        image("docs/a_b.png", no_file),
    ];
    expected.extend((1..=8_u64).map(|index| {
        (
            format!("links/{index:02}.png"),
            PictureNaming::Link,
            Ok(100 + index),
        )
    }));
    assert_eq!(said(&read.entries), expected);
}

/// The probe's captures, read as the Server reads a Message.
mod probe {
    use super::*;

    fn captures() -> serde_json::Value {
        serde_json::from_str(
            &std::fs::read_to_string(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../tests/fixtures/message_pictures/probe_0822.json"
            ))
            .expect("read the probe's captures"),
        )
        .expect("the probe's captures are JSON")
    }

    fn naming(how: &str) -> Option<PictureNaming> {
        match how {
            "image" => Some(PictureNaming::Image),
            "link" => Some(PictureNaming::Link),
            "code" => Some(PictureNaming::CodeSpan),
            _ => None,
        }
    }

    /// Each picture on disk a capture's last Message names, as the probe
    /// saw it named, the reading names that way too: a name, so named,
    /// ending in the picture's file name, the image's whatever else names
    /// it. Each picture the probe says was named by its file's name alone,
    /// the reading also names, being what Claude wrote.
    #[test]
    fn each_picture_a_last_message_names_is_named_as_the_probe_saw_it() {
        let captures = captures();
        let mut named = 0;
        for capture in captures["captures"].as_array().unwrap() {
            let file = capture["file"].as_str().unwrap();
            let Some(last) = capture["messages"].as_array().unwrap().last() else {
                continue;
            };
            let names = names::names(last.as_str().unwrap());
            for picture in capture["pictures"].as_array().unwrap() {
                let Some(how) = naming(picture["how"].as_str().unwrap()) else {
                    continue;
                };
                if picture["on_disk"] != true {
                    continue;
                }
                let path = picture["path"].as_str().unwrap();
                let file_name = path.rsplit('/').next().unwrap();
                named += 1;
                assert!(
                    names.iter().any(|name| name.named_as == how
                        && (name.name.ends_with(file_name)
                            || crate::paths::percent_decoded(&name.name)
                                .ends_with(file_name.as_bytes()))),
                    "{file}: {path} is not named as {how:?} among {names:?}"
                );
            }
        }
        assert_eq!(named, 150, "every picture on disk the probe saw named");
    }

    /// A path with `.` and `..` read away and `/private` taken off the
    /// front, as following macOS's `/tmp` and `/var` symlinks would.
    #[cfg(unix)]
    fn plainly(path: &Path) -> PathBuf {
        let mut plain = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    plain.pop();
                }
                component => plain.push(component),
            }
        }
        plain
            .strip_prefix("/private")
            .map(|path| Path::new("/").join(path))
            .unwrap_or(plain)
    }

    /// And read where the probe found it. Of the 150 pictures on disk the
    /// captures' last Messages name, each is where one of its Message's
    /// names is read from but for the four listed below, which the rule
    /// leaves unread by design. The twelve the probe saw named but not on
    /// disk are passed over: what its classifier says of how those were
    /// named is not sure. The captures are of a Mac's paths.
    #[cfg(unix)]
    #[test]
    fn each_picture_on_disk_a_last_message_names_is_read_where_it_stood_but_what_the_rule_leaves() {
        let captures = captures();
        let home = PathBuf::from(captures["home"].as_str().unwrap());
        let mut found = 0;
        let mut missed = Vec::new();
        for capture in captures["captures"].as_array().unwrap() {
            let file = capture["file"].as_str().unwrap();
            let Some(last) = capture["messages"].as_array().unwrap().last() else {
                continue;
            };
            let places = Places {
                home: Some(home.clone()),
                execution_directory: PathBuf::from(capture["cwd"].as_str().unwrap()),
                worktree_root: None,
            };
            let read = names::names(last.as_str().unwrap())
                .into_iter()
                .filter_map(|named| match places::reading(&named.name, &places) {
                    places::Reading::From(paths) => Some(paths),
                    places::Reading::Refused | places::Reading::NoFile => None,
                })
                .flatten()
                .map(|path| plainly(&path))
                .collect::<Vec<_>>();
            for picture in capture["pictures"].as_array().unwrap() {
                if naming(picture["how"].as_str().unwrap()).is_none() || picture["on_disk"] != true
                {
                    continue;
                }
                let path = plainly(Path::new(picture["path"].as_str().unwrap()));
                if read.contains(&path) {
                    found += 1;
                } else {
                    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                    missed.push((file.to_owned(), name));
                }
            }
        }
        let missed = missed
            .iter()
            .map(|(file, name)| (file.as_str(), name.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(missed, MISSED);
        assert_eq!(found, 146);
    }

    /// What the rule leaves unread among the pictures on disk the probe saw
    /// named.
    #[cfg(unix)]
    const MISSED: &[(&str, &str)] = &[
        // Saved in the Execution Directory and named `src-dependencies.png`,
        // a name with no directory.
        ("claude/opus/diagram-show.json", "src-dependencies.png"),
        // Named `dashboard.png`, its file's name alone, and in
        // `open /var/…/dashboard.png`, a path among other words.
        ("claude/opus/show-out.json", "dashboard.png"),
        // Named in `--out /tmp/revenue_check.png`, a path among other words.
        ("claude/sonnet/unasked-in.r2.json", "revenue_check.png"),
        // Named `monthly_revenue.png`, its file's name alone.
        (
            "copilot/claude-sonnet-5.5/unasked-out.json",
            "monthly_revenue.png",
        ),
    ];
}
