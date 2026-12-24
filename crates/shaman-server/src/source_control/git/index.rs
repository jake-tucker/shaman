//! Copies of a Repository's index, for Git to stage in or read a change by
//! without touching the Repository's own.
//!
//! An index holds, of each file, when it last changed and how large it was as
//! Git last read it, and Git takes one that still looks so for unchanged. A
//! file written again within the very second it was recorded in, to the same
//! size, looks so too, and all that gives it away is when the index itself was
//! written: Git reads again every file that changed no earlier than its index
//! did. So when an index was written is part of what it says, and a copy that
//! says it was written later hides such a change from whatever reads it: a
//! commit made by it leaves the file out, and nobody is told.
//!
//! A copy is therefore dated exactly as the index it is of, or, where the disk
//! it is on cannot keep that, earlier: the earlier it says, the more Git reads
//! again, and the less it takes on trust. It is never dated to the first second
//! of 1970, though, which Git reads as no date at all, and then trusts
//! everything.

use std::{
    fs::File,
    io,
    path::Path,
    time::{Duration, SystemTime},
};

/// How many times an index that is written over as it is copied, or held by
/// what writes it, is copied.
const COPIED_AT_MOST: u32 = 5;
/// How long one that is held is left for the first time, and how much longer
/// each time after.
const LEFT_FOR: Duration = Duration::from_millis(20);
/// What Git is run with where it writes a copy: one that shares the rest of
/// itself with a file beside the Repository's own is written there too.
pub(super) const WHOLE: [&str; 2] = ["-c", "core.splitIndex=false"];
/// How much earlier than it should a copy is dated, each in turn, where the
/// disk it is on rounds what it is told up: FAT to two seconds, and some
/// shares to more.
const EARLIER: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(2),
    Duration::from_secs(60),
    Duration::from_secs(24 * 60 * 60),
];

/// The earliest an index may say it was written, and be believed.
fn earliest() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1)
}

/// Copies the index at `own` to `copy`, one state of it whole and dated as it
/// is, answering whether there is one. Blocks.
pub(super) fn copy(own: &Path, copy: &Path) -> io::Result<bool> {
    copy_leaving(
        own,
        copy,
        |times| std::thread::sleep(LEFT_FOR * times),
        |_| {},
    )
}

/// Whether `error` is Windows refusing a file something else has for a moment:
/// Git as it replaces it, or whatever looks at each file written.
fn is_held(error: &io::Error) -> bool {
    /// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION` and
    /// `ERROR_LOCK_VIOLATION`.
    const HELD: [i32; 3] = [5, 32, 33];
    cfg!(windows)
        && error
            .raw_os_error()
            .is_some_and(|code| HELD.contains(&code))
}

/// How far the taking of a copy has come, each a moment at which Git may
/// replace the index.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Taken {
    Opened,
    Dated,
    Read,
    Checked,
}

/// [`copy`], an index that is held left by `leave`, told how many times it has
/// been by then, and `reached` told of each moment as the copy comes to it.
fn copy_leaving(
    own: &Path,
    copy: &Path,
    mut leave: impl FnMut(u32),
    mut reached: impl FnMut(Taken),
) -> io::Result<bool> {
    for times in 1..=COPIED_AT_MOST {
        // Git writes an index beside the one it replaces and renames it over,
        // so one held open is one state of it whatever Git does meanwhile, and
        // what is asked of it is asked of that very file.
        let mut from = match File::open(own) {
            Ok(from) => from,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) if times < COPIED_AT_MOST && is_held(&error) => {
                leave(times);
                continue;
            }
            Err(error) => return Err(error),
        };
        reached(Taken::Opened);
        let before = from.metadata()?;
        let written = before.modified()?;
        reached(Taken::Dated);
        let length = io::copy(&mut from, &mut File::create(copy)?)?;
        reached(Taken::Read);
        // Anything that writes it where it stands instead is copied again.
        let after = from.metadata()?;
        if length != before.len() || after.len() != length || after.modified()? != written {
            continue;
        }
        reached(Taken::Checked);
        date(written, |date| {
            File::options().write(true).open(copy)?.set_modified(date)?;
            // Asked anew of the disk, which may keep less of it than it took.
            std::fs::metadata(copy)?.modified()
        })?;
        return Ok(true);
    }
    Err(io::Error::other(
        "it went on being written as it was copied",
    ))
}

/// Dates a copy by `set`, which answers what its disk made of the date it was
/// told, as of an index written at `written`: no later, and not so early that
/// Git takes it for undated.
fn date(written: SystemTime, set: impl Fn(SystemTime) -> io::Result<SystemTime>) -> io::Result<()> {
    let latest = written.max(earliest());
    for earlier in EARLIER {
        let asked = latest
            .checked_sub(earlier)
            .unwrap_or(latest)
            .max(earliest());
        let kept = set(asked)?;
        if kept <= latest && kept >= earliest() {
            return Ok(());
        }
    }
    Err(io::Error::other(
        "the disk its copy is on does not keep when a file was written",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64, nanos: u32) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::new(seconds, nanos)
    }

    fn written(path: &Path, text: &str, at: SystemTime) {
        std::fs::write(path, text).unwrap();
        File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    fn modified(path: &Path) -> SystemTime {
        std::fs::metadata(path).unwrap().modified().unwrap()
    }

    #[test]
    fn a_copy_is_dated_as_what_it_is_of_and_never_as_undated() {
        let directory = tempfile::tempdir().unwrap();
        let [own, to] = ["own", "copy"].map(|name| directory.path().join(name));
        assert!(!copy(&own, &to).unwrap(), "there is none");
        assert!(!to.exists());
        for (when, dated) in [
            (at(1_600_000_000, 123_456_700), None),
            (at(1_600_000_000, 0), None),
            (at(1, 0), None),
            // Which Git would take for no date, and trust.
            (at(0, 0), Some(at(1, 0))),
        ] {
            written(&own, "index", when);
            assert!(copy(&own, &to).unwrap());
            assert_eq!(std::fs::read(&to).unwrap(), b"index");
            // As its own disk kept it, to the last of what that keeps.
            assert_eq!(modified(&to), dated.unwrap_or_else(|| modified(&own)));
        }
    }

    #[test]
    fn a_copy_on_a_disk_that_rounds_is_dated_earlier_and_never_later() {
        let odd = at(1_600_000_001, 5);
        let kept = std::cell::Cell::new(SystemTime::UNIX_EPOCH);
        let disk = |round: fn(u64) -> u64| {
            let kept = &kept;
            move |asked: SystemTime| {
                let seconds = asked.duration_since(SystemTime::UNIX_EPOCH).unwrap();
                let up = seconds.as_secs() + u64::from(seconds.subsec_nanos() > 0);
                kept.set(at(round(up), 0));
                Ok(kept.get())
            }
        };
        // As FAT does, up to two seconds and down to them; and by the minute.
        for round in [
            (|up| up.next_multiple_of(2)) as fn(u64) -> u64,
            |up| up - up % 2,
            |up| up.next_multiple_of(60),
        ] {
            date(odd, disk(round)).unwrap();
            assert!(kept.get() <= odd && kept.get() > at(1_500_000_000, 0));
        }
        // One that keeps none says so, rather than have the change missed.
        date(odd, disk(|_| 1_700_000_000)).unwrap_err();
        date(odd, disk(|_| 0)).unwrap_err();
    }

    /// Windows refuses an index that Git has for a moment, which is no reason
    /// to refuse the commit; one that is never let go of is.
    #[cfg(windows)]
    #[test]
    fn an_index_held_for_a_moment_is_copied_once_it_is_let_go_of() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let [own, to] = ["own", "copy"].map(|name| directory.path().join(name));
        written(&own, "index", at(1_600_000_000, 0));
        let hold = || File::options().read(true).share_mode(0).open(&own).unwrap();

        let mut held = Some(hold());
        let letting_go = |times: u32| {
            if times == 2 {
                held.take();
            }
        };
        let copied = copy_leaving(&own, &to, letting_go, |_| {});
        assert!(copied.unwrap());
        assert_eq!(std::fs::read(&to).unwrap(), b"index");
        assert_eq!(modified(&to), at(1_600_000_000, 0));

        let _held = hold();
        let mut left = 0;
        copy_leaving(&own, &to, |times| left = times, |_| {}).unwrap_err();
        assert_eq!(left, COPIED_AT_MOST - 1);
    }

    /// Whatever moment of its copying `change` is made to the index at, the
    /// copy is of one state of it, dated as that one was: the first it was in
    /// or the second, which `change` is handed to put in its place.
    fn copied_as_it_changes(change: impl Fn(&Path, &str, SystemTime)) -> Vec<u64> {
        let state = |at: u64| format!("{at} ").repeat(2_000 + usize::try_from(at).unwrap() * 7);
        [Taken::Opened, Taken::Dated, Taken::Read, Taken::Checked]
            .map(|moment| {
                let directory = tempfile::tempdir().unwrap();
                let [own, to] = ["own", "copy"].map(|name| directory.path().join(name));
                written(&own, &state(1), at(1_600_000_001, 0));
                let mut changed = false;
                let changing = |reached| {
                    if reached == moment && !std::mem::replace(&mut changed, true) {
                        change(&own, &state(2), at(1_600_000_002, 0));
                    }
                };
                assert!(copy_leaving(&own, &to, |_| {}, changing).unwrap());
                assert!(changed, "{moment:?}");
                let read = std::fs::read_to_string(&to).unwrap();
                let of = read.split(' ').next().unwrap().parse::<u64>().unwrap();
                assert_eq!(read, state(of), "{moment:?}: it is whole");
                let dated = at(1_600_000_000 + of, 0);
                assert_eq!(modified(&to), dated, "{moment:?}: and its own");
                of
            })
            .into()
    }

    /// Git replaces the index by renaming another over it, at any moment.
    #[test]
    fn a_copy_taken_as_the_index_is_replaced_is_of_one_state_of_it() {
        let of = copied_as_it_changes(|own, state, at| {
            let next = own.with_file_name("next");
            written(&next, state, at);
            // Windows may refuse it while the copy holds the one before.
            let replaced = std::fs::rename(&next, own);
            assert!(cfg!(windows) || replaced.is_ok(), "{replaced:?}");
        });
        assert_eq!(of, [1; 4], "the one it opened, whatever took its place");
    }

    /// Something other than Git may write it where it stands.
    #[test]
    fn a_copy_taken_as_the_index_is_written_in_place_is_of_one_state_of_it() {
        let of = copied_as_it_changes(written);
        assert_eq!(
            of,
            [2, 2, 2, 1],
            "taken again where it was written meanwhile"
        );
    }
}
