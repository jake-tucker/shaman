//! Reading the file a name points at, once, as a Picture (ADR-0086): any
//! regular file the Server's user can read, wherever it stands, with
//! symlinks followed. A directory, a device and a pipe are never opened, so
//! nothing a name points at can hold a read up; a file is told an image by
//! its first bytes, never by its name, and is read no further than a
//! Picture may be.

use std::{
    fs::{File, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
};

use crate::protocol::{AttachmentDescriptor, MAX_PICTURE_BYTES, PictureNotKept};

/// A file read as a Picture: its description, and its bytes.
#[derive(Debug)]
pub(crate) struct ReadPicture {
    pub(crate) descriptor: AttachmentDescriptor,
    pub(crate) bytes: Vec<u8>,
}

/// Reads the first of `candidates` that holds a regular file, which decides
/// what the name yields whatever it holds; a candidate holding nothing, or
/// something that is not a regular file, is passed over. Blocks, so it is
/// run off the runtime's threads.
pub(crate) fn read_first(candidates: &[PathBuf]) -> Result<ReadPicture, PictureNotKept> {
    let mut unreadable = false;
    for candidate in candidates {
        if names_a_device(candidate) {
            continue;
        }
        match std::fs::metadata(candidate) {
            Ok(metadata) if metadata.is_file() => return read_file(candidate, &metadata),
            Ok(_) => {}
            Err(error) if holds_nothing(&error) => {}
            Err(_) => unreadable = true,
        }
    }
    Err(if unreadable {
        PictureNotKept::Unreadable
    } else {
        PictureNotKept::NoFile
    })
}

/// Whether `path` names a device, a pipe or a stream as Windows reads one,
/// none of them a regular file, and a device or a pipe one that even looking
/// at would open: anything in its namespace of devices, `\\.\…` or a `\\?\`
/// that names no drive; a file named as a legacy device is, `NUL.png`,
/// `docs\COM1.png` or `COM1:a.png`, in any directory; and any file name
/// holding a `:`, which no regular file's does: what follows it is a stream
/// of the file before it, `chart.png:hidden`, or, before Windows 11, ends a
/// device's name. So it is passed over unlooked at.
#[cfg(windows)]
fn names_a_device(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let in_device_namespace = matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::DeviceNS(_) | Prefix::Verbatim(_))
    );
    in_device_namespace
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.contains(':') || is_a_legacy_device_name(name))
}

/// Whether a file named `name` is one of the devices Windows keeps a name
/// for in every directory, whatever follows the first `.` or `:` that ends
/// it.
#[cfg(any(windows, test))]
fn is_a_legacy_device_name(name: &str) -> bool {
    let stem = name
        .split(['.', ':'])
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str()) {
        return true;
    }
    let mut characters = stem.chars();
    let numbered = characters.by_ref().take(3).collect::<String>();
    let number = characters.collect::<Vec<_>>();
    (numbered == "COM" || numbered == "LPT")
        && matches!(number.as_slice(), [digit] if digit.is_ascii_digit() || "¹²³".contains(*digit))
}

/// Off Windows a device is looked at like any file, and is no regular one.
#[cfg(not(windows))]
fn names_a_device(_path: &Path) -> bool {
    false
}

/// Whether `error` says nothing stands at a path, as against something
/// standing there that could not be looked at.
fn holds_nothing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename
    )
}

fn read_file(path: &Path, metadata: &Metadata) -> Result<ReadPicture, PictureNotKept> {
    if metadata.len() > MAX_PICTURE_BYTES as u64 {
        return Err(PictureNotKept::TooLarge);
    }
    let file = open(path).map_err(|_| PictureNotKept::Unreadable)?;
    // What was looked at may have been swapped since for something no read
    // should wait on; what was opened is what is asked.
    match file.metadata() {
        Ok(opened) if opened.is_file() => {}
        Ok(_) => return Err(PictureNotKept::NoFile),
        Err(_) => return Err(PictureNotKept::Unreadable),
    }
    let mut bytes = Vec::new();
    file.take(MAX_PICTURE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| PictureNotKept::Unreadable)?;
    // A file that grew past a Picture's size since it was measured.
    if bytes.len() > MAX_PICTURE_BYTES {
        return Err(PictureNotKept::TooLarge);
    }
    let descriptor =
        crate::attachments::describe_picture(&bytes).ok_or(PictureNotKept::NotAnImage)?;
    Ok(ReadPicture { descriptor, bytes })
}

/// Opens `path` to read, without waiting on whatever stands there: a pipe
/// swapped in since it was looked at opens at once on Unix, and is then
/// refused as no regular file.
#[cfg(unix)]
fn open(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open(path: &Path) -> io::Result<File> {
    File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pictures::tests::png;

    #[test]
    fn a_picture_is_told_by_its_first_bytes_and_measured() {
        let directory = tempfile::tempdir().unwrap();
        let named_as_text = directory.path().join("chart.txt");
        std::fs::write(&named_as_text, png()).unwrap();
        let read = read_first(std::slice::from_ref(&named_as_text)).expect("a PNG is read");
        assert_eq!(read.descriptor.mime_type, "image/png");
        assert_eq!(
            read.descriptor.kind,
            crate::protocol::AttachmentKind::Image {
                width: 3,
                height: 2
            }
        );
        assert_eq!(read.descriptor.byte_length, png().len() as u64);
        assert_eq!(read.bytes, png());

        let named_as_png = directory.path().join("chart.png");
        std::fs::write(&named_as_png, b"<svg></svg>").unwrap();
        assert_eq!(
            read_first(&[named_as_png]).unwrap_err(),
            PictureNotKept::NotAnImage
        );
    }

    #[test]
    fn the_first_candidate_holding_a_file_decides_and_the_rest_are_passed_over() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.png");
        let a_directory = directory.path().join("a directory.png");
        std::fs::create_dir(&a_directory).unwrap();
        let not_an_image = directory.path().join("notes.png");
        std::fs::write(&not_an_image, b"notes").unwrap();
        let picture = directory.path().join("picture.png");
        std::fs::write(&picture, png()).unwrap();

        assert!(read_first(&[missing.clone(), a_directory.clone(), picture.clone()]).is_ok());
        assert_eq!(
            read_first(&[missing.clone(), not_an_image, picture]).unwrap_err(),
            PictureNotKept::NotAnImage,
            "the file standing first is the one read"
        );
        assert_eq!(
            read_first(&[missing, a_directory]).unwrap_err(),
            PictureNotKept::NoFile
        );
        assert_eq!(read_first(&[]).unwrap_err(), PictureNotKept::NoFile);
    }

    #[test]
    fn a_file_past_a_pictures_size_is_not_read_and_one_at_it_is() {
        let directory = tempfile::tempdir().unwrap();
        let at = directory.path().join("at.png");
        let mut bytes = png();
        bytes.resize(MAX_PICTURE_BYTES, 0);
        std::fs::write(&at, &bytes).unwrap();
        assert_eq!(
            read_first(std::slice::from_ref(&at))
                .expect("exactly a Picture's size is read")
                .descriptor
                .byte_length,
            MAX_PICTURE_BYTES as u64
        );
        let past = directory.path().join("past.png");
        bytes.push(0);
        std::fs::write(&past, &bytes).unwrap();
        assert_eq!(read_first(&[past]).unwrap_err(), PictureNotKept::TooLarge);
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_a_device_or_a_pipe_is_never_looked_at() {
        for path in [
            r"\\.\pipe\shaman-picture.png",
            r"\\.\COM1",
            r"\\?\pipe\shaman-picture.png",
            r"\\?\GLOBALROOT\Device\Null",
        ] {
            assert!(names_a_device(Path::new(path)), "{path}");
            assert_eq!(
                read_first(&[PathBuf::from(path)]).unwrap_err(),
                PictureNotKept::NoFile
            );
        }
        assert!(names_a_device(Path::new(r"C:\work\docs\COM1.png")));
        assert!(names_a_device(Path::new(r"C:\work\NUL.png")));
        assert!(names_a_device(Path::new(r"C:\work\docs\COM1:a.png")));
        assert!(names_a_device(Path::new(r"C:\work\docs\CON:a.png")));
        assert!(names_a_device(Path::new(r"C:\work\chart.png:hidden")));
        assert!(!names_a_device(Path::new(r"\\?\C:\Users\a.png")));
        assert!(!names_a_device(Path::new(r"C:\Users\a.png")));
    }

    #[test]
    fn a_legacy_device_name_is_told_whatever_follows_its_dot() {
        for name in [
            "NUL.png",
            "nul",
            "COM1.png",
            "lpt9.tar.png",
            "CON .png",
            "COM¹.png",
            "COM1:a.png",
            "NUL:x.png",
            "con:",
        ] {
            assert!(is_a_legacy_device_name(name), "{name}");
        }
        for name in [
            "NULL.png",
            "COM.png",
            "COM10.png",
            "console.png",
            "a.NUL.png",
        ] {
            assert!(!is_a_legacy_device_name(name), "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_followed() {
        let directory = tempfile::tempdir().unwrap();
        let picture = directory.path().join("picture.png");
        std::fs::write(&picture, png()).unwrap();
        let link = directory.path().join("link.png");
        std::os::unix::fs::symlink(&picture, &link).unwrap();
        assert!(read_first(&[link]).is_ok());
    }

    /// A pipe would hold a read until something wrote to it; it is never
    /// opened, and the name yields no file.
    #[cfg(unix)]
    #[test]
    fn a_pipe_or_a_device_is_never_read() {
        let directory = tempfile::tempdir().unwrap();
        let pipe = directory.path().join("pipe.png");
        let path = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: `path` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert_eq!(read_first(&[pipe]).unwrap_err(), PictureNotKept::NoFile);
        assert_eq!(
            read_first(&[PathBuf::from("/dev/zero")]).unwrap_err(),
            PictureNotKept::NoFile
        );
    }

    /// What was opened is what is asked, so a pipe found where a file was
    /// looked at is refused without a read waiting on it.
    #[cfg(unix)]
    #[test]
    fn a_pipe_swapped_in_after_the_look_is_refused_without_waiting() {
        let directory = tempfile::tempdir().unwrap();
        let picture = directory.path().join("picture.png");
        std::fs::write(&picture, png()).unwrap();
        let metadata = std::fs::metadata(&picture).unwrap();
        std::fs::remove_file(&picture).unwrap();
        let path = std::ffi::CString::new(picture.to_str().unwrap()).unwrap();
        // SAFETY: `path` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_file(&picture, &metadata).unwrap_err(),
            PictureNotKept::NoFile
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_servers_user_cannot_read_could_not_be_read() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let picture = directory.path().join("picture.png");
        std::fs::write(&picture, png()).unwrap();
        std::fs::set_permissions(&picture, std::fs::Permissions::from_mode(0o000)).unwrap();
        // A user who reads every file, as root does, reads this one too.
        if File::open(&picture).is_ok() {
            return;
        }
        assert_eq!(
            read_first(&[picture]).unwrap_err(),
            PictureNotKept::Unreadable
        );
    }
}
